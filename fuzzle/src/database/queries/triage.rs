use diesel::prelude::*;
use diesel::sql_types::{Bool, Float, Nullable, Text};

use crate::database::{BanReason, sql_query};

use super::super::schema::*;
use super::{Database, DatabaseError};

#[derive(Debug, Clone, QueryableByName, serde::Serialize)]
pub struct TriageRow {
    #[diesel(sql_type = Text)]
    pub file: String,
    #[diesel(sql_type = Text)]
    pub sticker: String,
    #[diesel(sql_type = Text)]
    pub set: String,
    #[diesel(sql_type = Nullable<Text>)]
    pub title: Option<String>,
    #[diesel(sql_type = Bool)]
    pub banned: bool,
    #[diesel(sql_type = Nullable<Float>)]
    pub score: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TriageSource {
    Ordered,
    Random,
    WouldBan,
    ClipVsClassifier,
}

macro_rules! banned_candidates {
    ($($cond:tt)+) => {
        concat!(
            "SELECT f.id AS file, min(b.id) AS sticker, b.sticker_set_id AS \"set\", 1 AS banned, f.moderation_score AS score
             FROM banned_sticker b JOIN sticker_file f ON f.id = b.sticker_file_id
             WHERE b.ban_reason IN (1, 3) AND f.allowed_at IS NULL AND NOT EXISTS (SELECT 1 FROM banned_sticker h WHERE h.sticker_file_id = f.id AND h.ban_reason IN (0, 2)) AND ",
            $($cond)+,
            " GROUP BY f.id"
        )
    };
}

macro_rules! live_candidates {
    ($($cond:tt)+) => {
        concat!(
            "SELECT f.id AS file, s.id AS sticker, s.sticker_set_id AS \"set\", 0 AS banned, f.moderation_score AS score
             FROM sticker_file f JOIN sticker s ON s.id = (SELECT min(id) FROM sticker WHERE sticker_file_id = f.id)
             WHERE f.allowed_at IS NULL AND ",
            $($cond)+
        )
    };
}

macro_rules! probes {
    ($limit:literal) => {
        concat!(
            "WITH RECURSIVE probe(i, u) AS (SELECT 1, random() / 18446744073709551616.0 + 0.5
             UNION ALL SELECT i + 1, random() / 18446744073709551616.0 + 0.5 FROM probe WHERE i < 2 * ",
            $limit,
            ") "
        )
    };
}

macro_rules! score_probes {
    ($low:literal, $high:literal) => {
        concat!(
            "f.id IN (SELECT (SELECT g.id FROM sticker_file g
                 WHERE g.allowed_at IS NULL AND g.moderation_score >= ", $low, " + (", $high, " - ", $low, ") * p.u AND g.moderation_score < ", $high, "
                 AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = g.id) ORDER BY g.moderation_score LIMIT 1) FROM probe p)"
        )
    };
}

macro_rules! rowid_probes {
    ($cond:literal) => {
        concat!(
            "f.rowid IN (SELECT (SELECT g.rowid FROM sticker_file g
                 WHERE g.rowid >= p.r AND g.rowid < p.r + 10000 AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = g.id) AND ",
            $cond,
            " ORDER BY g.rowid LIMIT 1) FROM (SELECT CAST(u * (SELECT max(rowid) FROM sticker_file) AS INTEGER) AS r FROM probe) p)"
        )
    };
}

macro_rules! candidate_columns {
    () => {
        "c.file, c.sticker, c.\"set\", (SELECT title FROM sticker_set WHERE id = c.\"set\") AS title, c.banned, c.score"
    };
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn triage_batch(&self, source: TriageSource, visible: f32, ban: f32, limit: i64) -> Result<Vec<TriageRow>, DatabaseError> {
        self.exec(move |conn| {
            let query = match source {
                TriageSource::Ordered => sql_query(concat!(
                    "WITH candidate AS (
                         SELECT * FROM (", banned_candidates!("1"), " ORDER BY coalesce(score, 1) LIMIT ?3)
                         UNION ALL SELECT * FROM (", live_candidates!("f.moderation_score >= (?1 + ?2) / 2 AND f.moderation_score < ?2"), " ORDER BY f.moderation_score LIMIT ?3)
                         UNION ALL SELECT * FROM (", live_candidates!("f.moderation_score >= ?1 AND f.moderation_score < (?1 + ?2) / 2"), " ORDER BY f.moderation_score DESC LIMIT ?3)
                     ) SELECT ", candidate_columns!(), " FROM candidate c
                     ORDER BY c.banned DESC, CASE WHEN c.banned THEN coalesce(c.score, 1) ELSE abs(c.score - (?1 + ?2) / 2) END
                     LIMIT ?3"
                )),
                TriageSource::Random => sql_query(concat!(
                    probes!("?3"),
                    ", candidate AS (
                         SELECT * FROM (", banned_candidates!("1"), " ORDER BY random() LIMIT ?3)
                         UNION ALL SELECT * FROM (", live_candidates!(score_probes!("?1", "?2")), ")
                     ) SELECT ", candidate_columns!(), " FROM candidate c ORDER BY random() LIMIT ?3"
                )),
                TriageSource::ClipVsClassifier => sql_query(concat!(
                    probes!("?3 / 2"),
                    ", candidate AS (
                         SELECT * FROM (", banned_candidates!(
                             "NOT EXISTS (SELECT 1 FROM banned_sticker x WHERE x.sticker_file_id = f.id AND x.ban_reason != 1)
                              AND coalesce(f.moderation_score, 0) < ?1"
                         ), " ORDER BY random() LIMIT ?3 / 2)
                         UNION ALL SELECT * FROM (", live_candidates!(score_probes!("?2", "1.000001")), " LIMIT ?3 / 2)
                     ) SELECT ", candidate_columns!(), " FROM candidate c ORDER BY random()"
                )),
                TriageSource::WouldBan => sql_query(concat!(
                    probes!("?3"),
                    "SELECT ", candidate_columns!(), " FROM (", live_candidates!(score_probes!("?2", "1.000001")), ") c ORDER BY random() LIMIT ?3"
                )),
            };
            Ok(query.bind::<Float, _>(visible).bind::<Float, _>(ban).bind::<diesel::sql_types::BigInt, _>(limit).load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self, files), err(Debug))]
    pub async fn triage_rows(&self, files: Vec<String>) -> Result<Vec<TriageRow>, DatabaseError> {
        let json = serde_json::to_string(&files)?;
        let rows: Vec<TriageRow> = self
            .exec(move |conn| {
                Ok::<_, DatabaseError>(sql_query(concat!(
                    "WITH candidate AS (",
                    banned_candidates!("f.id IN (SELECT value FROM json_each(?1))"),
                    " UNION ALL ",
                    live_candidates!("f.id IN (SELECT value FROM json_each(?1))"),
                    ") SELECT ", candidate_columns!(), " FROM candidate c"
                ))
                .bind::<Text, _>(json)
                .load(conn)?)
            })
            .await?;
        Ok(files.iter().filter_map(|file| rows.iter().find(|row| &row.file == file).cloned()).collect())
    }

    #[tracing::instrument(skip(self, files), err(Debug))]
    pub async fn first_human_decisions(&self, files: Vec<String>) -> Result<(Option<String>, Option<String>), DatabaseError> {
        self.exec(move |conn| {
            let banned: Vec<String> = banned_sticker::table
                .filter(banned_sticker::sticker_file_id.eq_any(&files).and(banned_sticker::ban_reason.eq_any([BanReason::Manual, BanReason::Confirmed])))
                .select(banned_sticker::sticker_file_id)
                .load(conn)?;
            let allowed: Vec<String> =
                sticker_file::table.filter(sticker_file::id.eq_any(&files).and(sticker_file::allowed_at.is_not_null())).select(sticker_file::id).load(conn)?;
            Ok((files.iter().find(|f| banned.contains(f)).cloned(), files.iter().find(|f| allowed.contains(f)).cloned()))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn confirm_ban(&self, file: String) -> Result<usize, DatabaseError> {
        self.exec(move |conn| {
            Ok(diesel::update(banned_sticker::table.filter(banned_sticker::sticker_file_id.eq(file)))
                .set(banned_sticker::ban_reason.eq(BanReason::Confirmed))
                .execute(conn)?)
        })
        .await
    }
}

#[derive(Debug, Clone)]
pub struct PreviewFile {
    pub file: String,
    pub sticker: String,
    pub set: String,
    pub score: Option<f32>,
    pub allowed: bool,
    pub hidden: bool,
    pub current: std::collections::BTreeSet<String>,
    pub switched: std::collections::BTreeSet<String>,
}

#[derive(QueryableByName)]
struct PreviewRow {
    #[diesel(sql_type = Text)]
    file: String,
    #[diesel(sql_type = Text)]
    sticker: String,
    #[diesel(sql_type = Text)]
    set: String,
    #[diesel(sql_type = Nullable<Float>)]
    score: Option<f32>,
    #[diesel(sql_type = Bool)]
    allowed: bool,
    #[diesel(sql_type = Bool)]
    hidden: bool,
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn preview_files(&self, limit: i64, model_yes: bool, model_no: bool, min_votes: i64) -> Result<Vec<PreviewFile>, DatabaseError> {
        let rule = self.rule.clone();
        self.exec(move |conn| {
            let rows: Vec<PreviewRow> = sql_query(
concat!(
                    probes!("?1"),
                    "SELECT f.id AS file, s.id AS sticker, s.sticker_set_id AS \"set\", f.moderation_score AS score,
                         f.allowed_at IS NOT NULL AS allowed, f.hidden
                     FROM sticker_file f JOIN sticker s ON s.id = (SELECT min(id) FROM sticker WHERE sticker_file_id = f.id)
                     WHERE ",
                    rowid_probes!("(g.moderation_score IS NOT NULL OR EXISTS (SELECT 1 FROM sticker_file_tag_vote v WHERE v.sticker_file_id = g.id AND v.is_model))"),
                    " ORDER BY random() LIMIT ?1"
                ),
            )
            .bind::<diesel::sql_types::BigInt, _>(limit)
            .load(conn)?;
            let mut files = vec![];
            for row in rows {
                let file = crate::util::StickerFileId::from(row.file.clone());
                let human = super::sticker_tagging::load_votes(conn, &file)?;
                let model: crate::tags::votes::ModelVotes = sticker_file_tag_vote::table
                    .filter(sticker_file_tag_vote::sticker_file_id.eq(&row.file).and(sticker_file_tag_vote::is_model))
                    .select((sticker_file_tag_vote::tag, sticker_file_tag_vote::vote))
                    .load::<(String, i64)>(conn)?
                    .into_iter()
                    .filter(|(_, vote)| if *vote > 0 { model_yes } else { model_no })
                    .collect();
                let counting = super::tag_model::load_model_votes(conn, &row.file, &rule)?;
                let closure = super::sticker_tagging::load_closure(conn, human.keys().map(|(tag, _)| tag).chain(model.keys()))?;
                files.push(PreviewFile {
                    current: crate::tags::votes::public_tags(&human, &counting, &closure, rule.min_votes),
                    switched: crate::tags::votes::public_tags(&human, &model, &closure, min_votes),
                    file: row.file,
                    sticker: row.sticker,
                    set: row.set,
                    score: row.score,
                    allowed: row.allowed,
                    hidden: row.hidden,
                });
            }
            Ok(files)
        })
        .await
    }
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn random_live_files(&self, limit: i64) -> Result<Vec<(String, String, String)>, DatabaseError> {
        #[derive(QueryableByName)]
        struct Row {
            #[diesel(sql_type = Text)]
            file: String,
            #[diesel(sql_type = Text)]
            sticker: String,
            #[diesel(sql_type = Text)]
            set: String,
        }
        self.exec(move |conn| {
            let rows: Vec<Row> = sql_query(
concat!(
                    probes!("?1"),
                    "SELECT f.id AS file, s.id AS sticker, s.sticker_set_id AS \"set\"
                     FROM sticker_file f JOIN sticker s ON s.id = (SELECT min(id) FROM sticker WHERE sticker_file_id = f.id)
                     WHERE ", rowid_probes!("1"), " ORDER BY random() LIMIT ?1"
                ),
            )
            .bind::<diesel::sql_types::BigInt, _>(limit)
            .load(conn)?;
            Ok(rows.into_iter().map(|r| (r.file, r.sticker, r.set)).collect())
        })
        .await
    }
}
