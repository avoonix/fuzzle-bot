use crate::{BanReason, sql, sql_query};
use diesel::prelude::*;
use diesel::sql_types::{BigInt, Bool, Float, Nullable, Text};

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
             WHERE ",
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
    #[tracing::instrument(skip(self, files), err(Debug))]
    pub async fn triage_rows(&self, files: Vec<String>) -> Result<Vec<TriageRow>, DatabaseError> {
        let json = serde_json::to_string(&files)?;
        let rows: Vec<TriageRow> = self
            .exec(move |conn| {
                Ok::<_, DatabaseError>(
                    sql_query(concat!(
                        "WITH candidate AS (",
                        banned_candidates!("f.id IN (SELECT value FROM json_each(?1))"),
                        " UNION ALL ",
                        live_candidates!("f.id IN (SELECT value FROM json_each(?1))"),
                        ") SELECT ",
                        candidate_columns!(),
                        " FROM candidate c"
                    ))
                    .bind::<Text, _>(json)
                    .load(conn)?,
                )
            })
            .await?;
        Ok(files
            .iter()
            .filter_map(|file| rows.iter().find(|row| &row.file == file).cloned())
            .collect())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn confirm_ban(&self, file: String) -> Result<usize, DatabaseError> {
        self.exec_write(move |conn| {
            Ok(diesel::update(banned_sticker::table.filter(banned_sticker::sticker_file_id.eq(file)))
                .set(banned_sticker::ban_reason.eq(BanReason::Confirmed))
                .execute(conn)?)
        })
        .await
    }
}

#[derive(Debug, Clone, QueryableByName, serde::Serialize)]
pub struct FeedRow {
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
    #[diesel(sql_type = Nullable<BigInt>)]
    pub reason: Option<i64>,
    #[diesel(sql_type = Text)]
    pub at: String,
    #[diesel(sql_type = Nullable<Float>)]
    pub score: Option<f32>,
    #[diesel(sql_type = Nullable<Float>)]
    pub hide_score: Option<f32>,
    #[diesel(sql_type = Bool)]
    pub human: bool,
    #[diesel(sql_type = Bool)]
    pub allowed: bool,
    #[diesel(sql_type = Bool)]
    pub hide_marked: bool,
}

macro_rules! feed_live {
    ($($cond:tt)+) => {
        concat!(
            "SELECT s.sticker_file_id AS file, s.id AS sticker, s.sticker_set_id AS \"set\", 0 AS banned, NULL AS reason, s.created_at AS at
             FROM sticker s WHERE ", $($cond)+
        )
    };
}

macro_rules! feed_banned {
    ($($cond:tt)+) => {
        concat!(
            "SELECT b.sticker_file_id AS file, b.id AS sticker, b.sticker_set_id AS \"set\", 1 AS banned, b.ban_reason AS reason, b.created_at AS at
             FROM banned_sticker b WHERE ", $($cond)+
        )
    };
}

macro_rules! feed_columns {
    () => {
        "c.file, c.sticker, c.\"set\", (SELECT title FROM sticker_set WHERE id = c.\"set\") AS title, c.banned, c.reason, CAST(c.at AS TEXT) AS at,
         (SELECT moderation_score FROM sticker_file WHERE id = c.file) AS score,
         (SELECT hide_score FROM sticker_file WHERE id = c.file) AS hide_score,
         EXISTS (SELECT 1 FROM banned_sticker h WHERE h.sticker_file_id = c.file AND h.ban_reason IN (0, 2))
             OR EXISTS (SELECT 1 FROM sticker_file m WHERE m.id = c.file AND (m.allowed_at IS NOT NULL OR m.hide_marked_at IS NOT NULL)) AS human,
         EXISTS (SELECT 1 FROM sticker_file m WHERE m.id = c.file AND m.allowed_at IS NOT NULL) AS allowed,
         EXISTS (SELECT 1 FROM sticker_file m WHERE m.id = c.file AND m.hide_marked_at IS NOT NULL) AS hide_marked"
    };
}

macro_rules! feed_new_banned {
    () => {
        concat!(
            feed_banned!(
                "(b.created_at, b.id) < (?1, ?2) AND b.ban_reason IN (1, 3) AND NOT b.file_unavailable AND b.sticker_file_id NOT IN (SELECT value FROM json_each(?3))
                 AND NOT EXISTS (SELECT 1 FROM banned_sticker h WHERE h.sticker_file_id = b.sticker_file_id AND h.ban_reason IN (0, 2))"
            ),
            " ORDER BY b.created_at DESC, b.id DESC LIMIT 1"
        )
    };
}

impl Database {
    #[tracing::instrument(skip(self, exclude), err(Debug))]
    pub async fn feed_banned(&self, exclude: Vec<String>) -> Result<Option<FeedRow>, DatabaseError> {
        let json = serde_json::to_string(&exclude)?;
        self.exec(move |conn| {
            Ok(sql_query(concat!(
                "WITH p(r) AS (SELECT CAST((random() / 18446744073709551616.0 + 0.5) * coalesce((SELECT max(rowid) FROM banned_sticker), 0) AS INTEGER)),
                 c AS (
                     SELECT * FROM (", feed_banned!("b.rowid >= (SELECT r FROM p) AND NOT b.file_unavailable AND b.sticker_file_id NOT IN (SELECT value FROM json_each(?1))"), " ORDER BY b.rowid LIMIT 1)
                     UNION ALL SELECT * FROM (", feed_banned!("NOT b.file_unavailable AND b.sticker_file_id NOT IN (SELECT value FROM json_each(?1))"), " ORDER BY b.rowid LIMIT 1)
                 ) SELECT ", feed_columns!(), " FROM c LIMIT 1"
            ))
            .bind::<Text, _>(json)
            .get_result(conn)
            .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self, exclude), err(Debug))]
    pub async fn feed_new(
        &self,
        before: Option<(String, String)>,
        exclude: Vec<String>,
    ) -> Result<Option<FeedRow>, DatabaseError> {
        let json = serde_json::to_string(&exclude)?;
        let (at, sticker) = before.unwrap_or_else(|| ("~".to_owned(), String::new()));
        self.exec(move |conn| {
            Ok(sql_query(concat!(
                "WITH c AS (
                     SELECT * FROM (",
                feed_live!(
                    "(s.created_at, s.id) < (?1, ?2) AND s.sticker_file_id NOT IN (SELECT value FROM json_each(?3))"
                ),
                " ORDER BY s.created_at DESC, s.id DESC LIMIT 1)
                     UNION ALL SELECT * FROM (",
                feed_new_banned!(),
                ")
                 ) SELECT ",
                feed_columns!(),
                " FROM c ORDER BY c.at DESC, c.sticker DESC LIMIT 1"
            ))
            .bind::<Text, _>(at)
            .bind::<Text, _>(sticker)
            .bind::<Text, _>(json)
            .get_result(conn)
            .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self, exclude), err(Debug))]
    pub async fn feed_newly_banned(
        &self,
        before: Option<(String, String)>,
        exclude: Vec<String>,
    ) -> Result<Option<FeedRow>, DatabaseError> {
        let json = serde_json::to_string(&exclude)?;
        let (at, sticker) = before.unwrap_or_else(|| ("~".to_owned(), String::new()));
        self.exec(move |conn| {
            Ok(sql_query(concat!("WITH c AS (", feed_new_banned!(), ") SELECT ", feed_columns!(), " FROM c"))
                .bind::<Text, _>(at)
                .bind::<Text, _>(sticker)
                .bind::<Text, _>(json)
                .get_result(conn)
                .optional()?)
        })
        .await
    }

    /// the newest live sticker before the cursor (import time, sticker id) whose file the user has no tag vote on
    #[tracing::instrument(skip(self, exclude), err(Debug))]
    pub async fn tag_feed_new(
        &self,
        before: Option<(String, String)>,
        exclude: Vec<String>,
        user: i64,
    ) -> Result<Option<FeedRow>, DatabaseError> {
        let json = serde_json::to_string(&exclude)?;
        let (at, sticker) = before.unwrap_or_else(|| ("~".to_owned(), String::new()));
        self.exec(move |conn| {
            Ok(sql_query(concat!(
                "WITH c AS (SELECT * FROM (", feed_live!(
                    "(s.created_at, s.id) < (?1, ?2) AND s.sticker_file_id NOT IN (SELECT value FROM json_each(?3))
                     AND NOT EXISTS (SELECT 1 FROM sticker_file f WHERE f.id = s.sticker_file_id AND f.file_unavailable)
                     AND NOT EXISTS (SELECT 1 FROM sticker_file_tag_vote v WHERE v.sticker_file_id = s.sticker_file_id AND v.user_id = ?4 AND NOT v.is_model)"
                ), " ORDER BY s.created_at DESC, s.id DESC LIMIT 1)) SELECT ", feed_columns!(), " FROM c"
            ))
            .bind::<Text, _>(at)
            .bind::<Text, _>(sticker)
            .bind::<Text, _>(json)
            .bind::<BigInt, _>(user)
            .get_result(conn)
            .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn feed_row(&self, file: String) -> Result<Option<FeedRow>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sql_query(concat!(
                "WITH c AS (
                     SELECT * FROM (",
                feed_live!("s.sticker_file_id = ?1"),
                " ORDER BY s.id LIMIT 1)
                     UNION ALL SELECT * FROM (",
                feed_banned!("b.sticker_file_id = ?1"),
                " ORDER BY b.id LIMIT 1)
                 ) SELECT ",
                feed_columns!(),
                " FROM c ORDER BY c.banned LIMIT 1"
            ))
            .bind::<Text, _>(file)
            .get_result(conn)
            .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn file_sets(&self, file: String) -> Result<std::collections::BTreeSet<String>, DatabaseError> {
        self.exec(move |conn| {
            let live: Vec<String> = sticker::table
                .filter(sticker::sticker_file_id.eq(&file))
                .select(sticker::sticker_set_id)
                .load(conn)?;
            let banned: Vec<String> = banned_sticker::table
                .filter(banned_sticker::sticker_file_id.eq(&file))
                .select(banned_sticker::sticker_set_id)
                .load(conn)?;
            Ok(live.into_iter().chain(banned).collect())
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
    pub hide_score: Option<f32>,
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
    #[diesel(sql_type = Nullable<Float>)]
    hide_score: Option<f32>,
    #[diesel(sql_type = Bool)]
    allowed: bool,
    #[diesel(sql_type = Bool)]
    hidden: bool,
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn preview_files(
        &self,
        limit: i64,
        model_yes: bool,
        model_no: bool,
        min_votes: i64,
    ) -> Result<Vec<PreviewFile>, DatabaseError> {
        let rule = self.rule.clone();
        self.exec(move |conn| {
            let rows: Vec<PreviewRow> = sql_query(
concat!(
                    probes!("?1"),
                    "SELECT f.id AS file, s.id AS sticker, s.sticker_set_id AS \"set\", f.moderation_score AS score, f.hide_score,
                         f.allowed_at IS NOT NULL OR f.hide_marked_at IS NOT NULL AS allowed, f.hidden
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
                let file = crate::StickerFileId::from(row.file.clone());
                let human = super::sticker_tagging::load_votes(conn, &file)?;
                let model: crate::votes::ModelVotes = sticker_file_tag_vote::table
                    .filter(sticker_file_tag_vote::sticker_file_id.eq(&row.file).and(sticker_file_tag_vote::is_model))
                    .select((sticker_file_tag_vote::tag, sticker_file_tag_vote::vote))
                    .load::<(String, i64)>(conn)?
                    .into_iter()
                    .filter(|(_, vote)| if *vote > 0 { model_yes } else { model_no })
                    .collect();
                let counting = super::tag_model::load_model_votes(conn, &row.file, &rule)?;
                let weights = super::tag_model::load_weights(conn, &rule)?;
                let closure = super::sticker_tagging::load_closure(conn, human.keys().map(|(tag, _)| tag).chain(model.keys()))?;
                files.push(PreviewFile {
                    current: crate::votes::public_tags(&human, &counting, &weights, &closure, rule.min_votes),
                    switched: crate::votes::public_tags(&human, &model, &weights, &closure, min_votes),
                    file: row.file,
                    sticker: row.sticker,
                    set: row.set,
                    score: row.score,
                    hide_score: row.hide_score,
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
                     WHERE ", rowid_probes!("NOT g.file_unavailable"), " ORDER BY random() LIMIT ?1"
                ),
            )
            .bind::<diesel::sql_types::BigInt, _>(limit)
            .load(conn)?;
            Ok(rows.into_iter().map(|r| (r.file, r.sticker, r.set)).collect())
        })
        .await
    }
}

#[derive(QueryableByName)]
struct Name {
    #[diesel(sql_type = Text)]
    name: String,
}

impl Database {
    #[tracing::instrument(skip(self, exclude), err(Debug))]
    pub async fn feed_disagreement(
        &self,
        old_banned: bool,
        visible: f32,
        exclude: Vec<String>,
    ) -> Result<Option<String>, DatabaseError> {
        let json = serde_json::to_string(&exclude)?;
        self.exec(move |conn| {
            let query = if old_banned {
                sql_query(
                    "WITH p(r) AS (SELECT CAST((random() / 18446744073709551616.0 + 0.5) * coalesce((SELECT max(rowid) FROM banned_sticker), 0) AS INTEGER))
                     SELECT b.sticker_file_id AS name FROM banned_sticker b JOIN sticker_file f ON f.id = b.sticker_file_id
                     WHERE b.rowid >= (SELECT r FROM p) AND b.rowid < (SELECT r FROM p) + 20000 AND b.ban_reason = 1 AND NOT b.file_unavailable
                       AND f.moderation_score < ?1 AND b.sticker_file_id NOT IN (SELECT value FROM json_each(?2))
                       AND NOT EXISTS (SELECT 1 FROM banned_sticker h WHERE h.sticker_file_id = b.sticker_file_id AND h.ban_reason IN (0, 2))
                     ORDER BY b.rowid LIMIT 1",
                )
            } else {
                sql_query(
                    "WITH p(u) AS (SELECT random() / 18446744073709551616.0 + 0.5)
                     SELECT g.id AS name FROM sticker_file g
                     WHERE g.moderation_score >= ?1 + (1.000001 - ?1) * (SELECT u FROM p) AND NOT g.file_unavailable
                       AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = g.id) AND g.id NOT IN (SELECT value FROM json_each(?2))
                     ORDER BY g.moderation_score LIMIT 1",
                )
            };
            Ok(query.bind::<Float, _>(visible).bind::<Text, _>(json).get_result::<Name>(conn).optional()?.map(|row| row.name))
        })
        .await
    }
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn feed_extreme(&self, ban: f32, limit: i64) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            let rows: Vec<Name> = sql_query(
                "SELECT name FROM (
                     SELECT f.id AS name, f.moderation_score AS wrong FROM sticker_file f
                     WHERE f.moderation_score >= ?1 AND f.allowed_at IS NOT NULL AND NOT f.file_unavailable
                       AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = f.id)
                     UNION SELECT f.id, 1 - f.moderation_score FROM banned_sticker b CROSS JOIN sticker_file f ON f.id = b.sticker_file_id
                     WHERE f.moderation_score < ?1 AND b.ban_reason IN (0, 2) AND NOT b.file_unavailable
                 ) ORDER BY wrong DESC, name LIMIT ?2",
            )
            .bind::<Float, _>(ban)
            .bind::<BigInt, _>(limit)
            .load(conn)?;
            Ok(rows.into_iter().map(|row| row.name).collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn feed_almost_banned(&self, ban: f32, limit: i64) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_file::table
                .filter(sticker_file::moderation_score.lt(ban))
                .filter(sticker_file::allowed_at.is_null())
                .filter(sticker_file::hide_marked_at.is_null())
                .filter(sticker_file::file_unavailable.eq(false))
                .filter(diesel::dsl::exists(sticker::table.filter(sticker::sticker_file_id.eq(sticker_file::id))))
                .order_by(sticker_file::moderation_score.desc())
                .limit(limit)
                .select(sticker_file::id)
                .load(conn)?)
        })
        .await
    }
}

#[derive(Debug, Clone, QueryableByName)]
pub struct FoundSet {
    #[diesel(sql_type = Text)]
    pub id: String,
    #[diesel(sql_type = Nullable<Text>)]
    pub title: Option<String>,
    #[diesel(sql_type = Nullable<BigInt>)]
    pub reason: Option<i64>,
    #[diesel(sql_type = Nullable<Text>)]
    pub removed_at: Option<String>,
    #[diesel(sql_type = Bool)]
    pub fetching: bool,
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn find_set(&self, name: String) -> Result<Option<FoundSet>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sql_query(
                "WITH c AS (
                     SELECT id, title, NULL AS reason, NULL AS removed_at FROM sticker_set WHERE id = ?1 COLLATE NOCASE
                     UNION ALL SELECT id, NULL, reason, CAST(removed_at AS TEXT) FROM removed_set WHERE id = ?1 COLLATE NOCASE
                 ) SELECT c.id, c.title, c.reason, c.removed_at, EXISTS (SELECT 1 FROM job WHERE kind = ?2 AND target = c.id) AS fetching
                 FROM c ORDER BY c.id = ?1 DESC LIMIT 1",
            )
            .bind::<Text, _>(name)
            .bind::<diesel::sql_types::Integer, _>(super::JobKind::Fetch as i32)
            .get_result(conn)
            .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_feed_files(&self, set: String) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            let live: Vec<String> = sticker::table
                .filter(sticker::sticker_set_id.eq(&set))
                .order(sql::<BigInt>("sticker.rowid").desc())
                .select(sticker::sticker_file_id)
                .load(conn)?;
            let banned: Vec<String> = banned_sticker::table
                .filter(banned_sticker::sticker_set_id.eq(&set))
                .order((banned_sticker::created_at.desc(), banned_sticker::id.desc()))
                .select(banned_sticker::sticker_file_id)
                .load(conn)?;
            Ok(itertools::Itertools::unique(live.into_iter().chain(banned)).collect())
        })
        .await
    }
}
