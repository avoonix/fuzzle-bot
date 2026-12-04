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

macro_rules! candidate_table {
    () => {
        "WITH candidate AS (
             SELECT f.id AS file, min(b.id) AS sticker, min(b.sticker_set_id) AS \"set\", 1 AS banned, f.moderation_score AS score
             FROM sticker_file f JOIN banned_sticker b ON b.sticker_file_id = f.id
             WHERE f.allowed_at IS NULL AND NOT EXISTS (SELECT 1 FROM banned_sticker h WHERE h.sticker_file_id = f.id AND h.ban_reason IN (0, 2))
             GROUP BY f.id
             UNION ALL
             SELECT f.id, min(s.id), min(s.sticker_set_id), 0, f.moderation_score
             FROM sticker_file f JOIN sticker s ON s.sticker_file_id = f.id
             WHERE f.allowed_at IS NULL
             GROUP BY f.id
         ) "
    };
}

macro_rules! candidate_columns {
    () => {
        "c.file, c.sticker, c.\"set\", (SELECT title FROM sticker_set WHERE id = c.\"set\") AS title, c.banned, c.score"
    };
}

macro_rules! candidates {
    () => {
        concat!(candidate_table!(), "SELECT ", candidate_columns!(), " FROM candidate c")
    };
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn triage_batch(&self, source: TriageSource, visible: f32, ban: f32, limit: i64) -> Result<Vec<TriageRow>, DatabaseError> {
        self.exec(move |conn| {
            let query = match source {
                TriageSource::Ordered => {
                    sql_query(concat!(candidates!(),
                        " WHERE c.banned OR (c.score >= ?1 AND c.score < ?2)
                         ORDER BY c.banned DESC, CASE WHEN c.banned THEN coalesce(c.score, 1) ELSE abs(c.score - (?1 + ?2) / 2) END
                         LIMIT ?3"
                    ))
                }
                TriageSource::Random => sql_query(concat!(candidates!(),
                    " WHERE c.banned OR (c.score >= ?1 AND c.score < ?2) ORDER BY random() LIMIT ?3"
                )),
                TriageSource::ClipVsClassifier => sql_query(concat!(
                    candidate_table!(),
                    "SELECT * FROM (SELECT ",
                    candidate_columns!(),
                    ", row_number() OVER (PARTITION BY c.banned ORDER BY random()) AS n FROM candidate c
                      WHERE NOT EXISTS (SELECT 1 FROM banned_sticker b WHERE b.sticker_file_id = c.file AND b.ban_reason != 1)
                      AND ((c.banned AND coalesce(c.score, 0) < ?1) OR (NOT c.banned AND c.score >= ?2)))
                     WHERE n <= ?3 / 2 ORDER BY random()"
                )),
                TriageSource::WouldBan => sql_query(concat!(candidates!(),
                    " WHERE NOT c.banned AND c.score >= ?2 ORDER BY random() LIMIT ?3"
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
                Ok::<_, DatabaseError>(sql_query(concat!(candidates!(),
                    " WHERE c.file IN (SELECT value FROM json_each(?1))"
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
                "SELECT f.id AS file, min(s.id) AS sticker, min(s.sticker_set_id) AS \"set\", f.moderation_score AS score,
                     f.allowed_at IS NOT NULL AS allowed, f.hidden
                 FROM sticker_file f JOIN sticker s ON s.sticker_file_id = f.id
                 WHERE f.moderation_score IS NOT NULL OR EXISTS (SELECT 1 FROM sticker_file_tag_vote v WHERE v.sticker_file_id = f.id AND v.is_model)
                 GROUP BY f.id ORDER BY random() LIMIT ?1",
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
                "SELECT sticker_file_id AS file, min(id) AS sticker, min(sticker_set_id) AS \"set\" FROM sticker
                 GROUP BY sticker_file_id ORDER BY random() LIMIT ?1",
            )
            .bind::<diesel::sql_types::BigInt, _>(limit)
            .load(conn)?;
            Ok(rows.into_iter().map(|r| (r.file, r.sticker, r.set)).collect())
        })
        .await
    }
}
