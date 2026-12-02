use chrono::{NaiveDateTime, TimeDelta};
use diesel::{
    prelude::*,
    sql_types::{BigInt, Integer, Nullable, Text, Timestamp},
};

use super::{super::{DatabaseError, sql_query}, Database};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum JobKind {
    Fetch = 0,
    Embed = 1,
    EdgePoint = 2,
    EmbedTag = 3,
    EmbedBanned = 4,
}

impl JobKind {
    pub const ALL: [Self; 5] = [Self::Fetch, Self::Embed, Self::EdgePoint, Self::EmbedTag, Self::EmbedBanned];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Embed => "embed",
            Self::EdgePoint => "edge_point",
            Self::EmbedTag => "embed_tag",
            Self::EmbedBanned => "embed_banned",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i32)]
pub enum Priority {
    Person = 1,
    Discovery = 2,
    Maintenance = 3,
    Backfill = 4,
}

impl Priority {
    const fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Person,
            2 => Self::Discovery,
            3 => Self::Maintenance,
            _ => Self::Backfill,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: i64,
    pub kind: JobKind,
    pub target: String,
    pub model: String,
    pub priority: Priority,
    pub user_id: Option<i64>,
    pub telegram_pack_id: Option<i64>,
    pub attempts: i32,
    pub version: i32,
}

#[derive(QueryableByName)]
struct JobRow {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = Integer)]
    kind: i32,
    #[diesel(sql_type = Text)]
    target: String,
    #[diesel(sql_type = Text)]
    model: String,
    #[diesel(sql_type = Integer)]
    priority: i32,
    #[diesel(sql_type = Nullable<BigInt>)]
    user_id: Option<i64>,
    #[diesel(sql_type = Nullable<BigInt>)]
    telegram_pack_id: Option<i64>,
    #[diesel(sql_type = Integer)]
    attempts: i32,
    #[diesel(sql_type = Integer)]
    version: i32,
}

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = BigInt)]
    count: i64,
}

#[derive(QueryableByName)]
struct Backfill {
    #[diesel(sql_type = Integer)]
    pass: i32,
    #[diesel(sql_type = Text)]
    cursor: String,
    #[diesel(sql_type = Nullable<Timestamp>)]
    done_at: Option<NaiveDateTime>,
}

#[derive(QueryableByName)]
struct Id {
    #[diesel(sql_type = Text)]
    id: String,
}

const BACKFILL_PASSES: [&str; 3] = [
    "SELECT id FROM banned_sticker WHERE id > ?1 AND NOT file_unavailable ORDER BY id LIMIT ?2",
    "SELECT id FROM sticker_file f WHERE id > ?1 AND NOT file_unavailable AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = f.id) AND (
         EXISTS (SELECT 1 FROM sticker_file_tag WHERE sticker_file_id = f.id)
         OR EXISTS (SELECT 1 FROM sticker s JOIN sticker_user u ON u.sticker_id = s.id WHERE s.sticker_file_id = f.id AND u.is_favorite)
         OR EXISTS (SELECT 1 FROM sticker s JOIN sticker_set ss ON ss.id = s.sticker_set_id
                    WHERE s.sticker_file_id = f.id AND NOT ss.is_pending AND ss.created_at >= '2026-02-06')
     ) ORDER BY id LIMIT ?2",
    "SELECT id FROM sticker_file f WHERE id > ?1 AND NOT file_unavailable AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = f.id)
     ORDER BY id LIMIT ?2",
];

pub const MAX_ATTEMPTS: i32 = 10;

#[must_use]
pub fn retry_delay(attempts: i32) -> TimeDelta {
    TimeDelta::minutes(1 << (attempts - 1).clamp(0, 6)).min(TimeDelta::hours(1))
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn queue_job(
        &self,
        kind: JobKind,
        target: String,
        model: &'static str,
        priority: Priority,
        user_id: Option<i64>,
        telegram_pack_id: Option<i64>,
        now: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query(
                "INSERT INTO job (kind, target, model, priority, user_id, telegram_pack_id, not_before, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
                 ON CONFLICT (kind, target, model) DO UPDATE SET
                    user_id = CASE WHEN excluded.priority < job.priority THEN excluded.user_id ELSE job.user_id END,
                    priority = min(job.priority, excluded.priority),
                    not_before = min(job.not_before, excluded.not_before),
                    telegram_pack_id = coalesce(job.telegram_pack_id, excluded.telegram_pack_id)",
            )
            .bind::<Integer, _>(kind as i32)
            .bind::<Text, _>(target)
            .bind::<Text, _>(model)
            .bind::<Integer, _>(priority as i32)
            .bind::<Nullable<BigInt>, _>(user_id)
            .bind::<Nullable<BigInt>, _>(telegram_pack_id)
            .bind::<Timestamp, _>(now)
            .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn next_job(&self, kinds: &[JobKind], models: &[&str], now: NaiveDateTime) -> Result<Option<Job>, DatabaseError> {
        let kinds = serde_json::to_string(&kinds.iter().map(|kind| *kind as i32).collect::<Vec<_>>())?;
        let models = serde_json::to_string(models)?;
        self.exec(move |conn| {
            let person = sql_query(
                "SELECT id, kind, target, model, priority, user_id, telegram_pack_id, attempts, version FROM job j
                 WHERE kind IN (SELECT value FROM json_each(?1)) AND model IN (SELECT value FROM json_each(?3)) AND priority = 1 AND not_before <= ?2
                 ORDER BY (SELECT count(*) FROM job e WHERE e.kind = j.kind AND e.priority = 1 AND e.user_id IS j.user_id AND e.id < j.id), id
                 LIMIT 1",
            )
            .bind::<Text, _>(&kinds)
            .bind::<Timestamp, _>(now)
            .bind::<Text, _>(&models)
            .get_result::<JobRow>(conn)
            .optional()?;
            let row = match person {
                Some(row) => Some(row),
                None => sql_query(
                    "SELECT id, kind, target, model, priority, user_id, telegram_pack_id, attempts, version FROM job
                     WHERE kind IN (SELECT value FROM json_each(?1)) AND model IN (SELECT value FROM json_each(?3)) AND not_before <= ?2
                     ORDER BY priority, id LIMIT 1",
                )
                .bind::<Text, _>(&kinds)
                .bind::<Timestamp, _>(now)
                .bind::<Text, _>(&models)
                .get_result::<JobRow>(conn)
                .optional()?,
            };
            Ok(row.map(|row| Job {
                id: row.id,
                kind: JobKind::ALL.into_iter().find(|kind| *kind as i32 == row.kind).unwrap_or(JobKind::Fetch),
                target: row.target,
                model: row.model,
                priority: Priority::from_i32(row.priority),
                user_id: row.user_id,
                telegram_pack_id: row.telegram_pack_id,
                attempts: row.attempts,
                version: row.version,
            }))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn finish_job(&self, job: &Job) -> Result<(), DatabaseError> {
        let (id, version) = (job.id, job.version);
        self.exec(move |conn| {
            sql_query("DELETE FROM job WHERE id = ?1 AND version = ?2").bind::<BigInt, _>(id).bind::<Integer, _>(version).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self, targets), err(Debug))]
    pub async fn queue_jobs(
        &self,
        kind: JobKind,
        targets: Vec<String>,
        model: &'static str,
        priority: Priority,
        now: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        let targets = serde_json::to_string(&targets)?;
        self.exec(move |conn| {
            sql_query(
                "INSERT OR IGNORE INTO job (kind, target, model, priority, not_before, created_at)
                 SELECT ?1, value, ?2, ?3, ?4, ?4 FROM json_each(?5)",
            )
            .bind::<Integer, _>(kind as i32)
            .bind::<Text, _>(model)
            .bind::<Integer, _>(priority as i32)
            .bind::<Timestamp, _>(now)
            .bind::<Text, _>(targets)
            .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self, job), err(Debug))]
    pub async fn due_jobs_like(&self, job: &Job, now: NaiveDateTime, limit: i64) -> Result<Vec<(i64, String)>, DatabaseError> {
        #[derive(QueryableByName)]
        struct Row {
            #[diesel(sql_type = BigInt)]
            id: i64,
            #[diesel(sql_type = Text)]
            target: String,
        }
        let (kind, model, id) = (job.kind as i32, job.model.clone(), job.id);
        self.exec(move |conn| {
            let rows: Vec<Row> = sql_query(
                "SELECT id, target FROM job WHERE kind = ?1 AND model = ?2 AND id != ?3 AND not_before <= ?4 ORDER BY priority, id LIMIT ?5",
            )
            .bind::<Integer, _>(kind)
            .bind::<Text, _>(model)
            .bind::<BigInt, _>(id)
            .bind::<Timestamp, _>(now)
            .bind::<BigInt, _>(limit)
            .load(conn)?;
            Ok(rows.into_iter().map(|row| (row.id, row.target)).collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn waiting_targets(&self, kind: JobKind, model: &'static str) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            let ids: Vec<Id> = sql_query("SELECT target AS id FROM job WHERE kind = ?1 AND model = ?2")
                .bind::<Integer, _>(kind as i32)
                .bind::<Text, _>(model)
                .load(conn)?;
            Ok(ids.into_iter().map(|row| row.id).collect())
        })
        .await
    }

    #[tracing::instrument(skip(self, names), err(Debug))]
    pub async fn tag_and_alias_names(&self, names: Option<Vec<String>>) -> Result<Vec<String>, DatabaseError> {
        let names = names.map(|names| serde_json::to_string(&names)).transpose()?;
        self.exec(move |conn| {
            let ids: Vec<Id> = sql_query(
                "SELECT id FROM (SELECT id FROM tag UNION SELECT alias AS id FROM tag_alias)
                 WHERE ?1 IS NULL OR id IN (SELECT value FROM json_each(?1))",
            )
            .bind::<Nullable<Text>, _>(names)
            .load(conn)?;
            Ok(ids.into_iter().map(|row| row.id).collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn delete_job(&self, id: i64) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query("DELETE FROM job WHERE id = ?1").bind::<BigInt, _>(id).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn retry_job(&self, id: i64, attempts: i32, not_before: NaiveDateTime) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query("UPDATE job SET attempts = ?2, not_before = ?3 WHERE id = ?1")
                .bind::<BigInt, _>(id)
                .bind::<Integer, _>(attempts)
                .bind::<Timestamp, _>(not_before)
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn queue_due_refetches(&self, now: NaiveDateTime) -> Result<usize, DatabaseError> {
        self.exec(move |conn| {
            Ok(sql_query(
                "INSERT INTO job (kind, target, model, priority, not_before, created_at)
                 SELECT ?1, id, '', ?2, ?3, ?3 FROM sticker_set
                 WHERE next_fetch_at IS NULL OR next_fetch_at <= ?3
                 ORDER BY next_fetch_at
                 ON CONFLICT (kind, target, model) DO NOTHING",
            )
            .bind::<Integer, _>(JobKind::Fetch as i32)
            .bind::<Integer, _>(Priority::Maintenance as i32)
            .bind::<Timestamp, _>(now)
            .execute(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_fetched(&self, set_id: String, changed: bool, now: NaiveDateTime) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query(
                "UPDATE sticker_set SET last_fetched = ?2,
                    fetch_interval_days = CASE WHEN ?3 THEN 1 ELSE min(fetch_interval_days * 2, 30) END,
                    next_fetch_at = datetime(?2, '+' || CASE WHEN ?3 THEN 1 ELSE min(fetch_interval_days * 2, 30) END || ' days')
                 WHERE id = ?1",
            )
            .bind::<Text, _>(set_id)
            .bind::<Timestamp, _>(now)
            .bind::<diesel::sql_types::Bool, _>(changed)
            .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn postpone_fetch(&self, set_id: String, now: NaiveDateTime) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query("UPDATE sticker_set SET next_fetch_at = datetime(?2, '+' || fetch_interval_days || ' days') WHERE id = ?1")
                .bind::<Text, _>(set_id)
                .bind::<Timestamp, _>(now)
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_file_unavailable(&self, file_id: String, unavailable: bool) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query("UPDATE sticker_file SET file_unavailable = ?2 WHERE id = ?1")
                .bind::<Text, _>(file_id)
                .bind::<diesel::sql_types::Bool, _>(unavailable)
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn is_file_unavailable(&self, file_id: String) -> Result<bool, DatabaseError> {
        self.exec(move |conn| {
            let count = sql_query("SELECT count(*) AS count FROM sticker_file WHERE id = ?1 AND file_unavailable")
                .bind::<Text, _>(file_id)
                .get_result::<Count>(conn)?;
            Ok(count.count > 0)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn backfill_step(&self, model: &'static str, queued: i64, now: NaiveDateTime) -> Result<bool, DatabaseError> {
        self.exec(move |conn| {
            conn.immediate_transaction(|conn| {
                sql_query("INSERT OR IGNORE INTO backfill (model) VALUES (?1)").bind::<Text, _>(model).execute(conn)?;
                let waiting: Count = sql_query("SELECT count(*) AS count FROM job WHERE kind IN (1, 4) AND model = ?1 AND priority = 4")
                    .bind::<Text, _>(model)
                    .get_result(conn)?;
                let mut room = queued - waiting.count;
                loop {
                    let state: Backfill =
                        sql_query("SELECT pass, cursor, done_at FROM backfill WHERE model = ?1").bind::<Text, _>(model).get_result(conn)?;
                    if state.done_at.is_some() {
                        return Ok(false);
                    }
                    if room <= 0 {
                        return Ok(true);
                    }
                    let ids: Vec<Id> =
                        sql_query(BACKFILL_PASSES[state.pass as usize]).bind::<Text, _>(state.cursor).bind::<BigInt, _>(room).load(conn)?;
                    let kind = if state.pass == 0 { JobKind::EmbedBanned } else { JobKind::Embed };
                    sql_query(
                        "INSERT OR IGNORE INTO job (kind, target, model, priority, not_before, created_at)
                         SELECT ?1, value, ?2, 4, ?3, ?3 FROM json_each(?4)",
                    )
                    .bind::<Integer, _>(kind as i32)
                    .bind::<Text, _>(model)
                    .bind::<Timestamp, _>(now)
                    .bind::<Text, _>(serde_json::to_string(&ids.iter().map(|row| &row.id).collect::<Vec<_>>())?)
                    .execute(conn)?;
                    let (pass, cursor, done_at) = match ids.last() {
                        Some(last) if ids.len() as i64 == room => (state.pass, last.id.clone(), None),
                        _ if state.pass < 2 => (state.pass + 1, String::new(), None),
                        _ => (state.pass, String::new(), Some(now)),
                    };
                    room -= ids.len() as i64;
                    sql_query("UPDATE backfill SET pass = ?2, cursor = ?3, done_at = ?4 WHERE model = ?1")
                        .bind::<Text, _>(model)
                        .bind::<Integer, _>(pass)
                        .bind::<Text, _>(cursor)
                        .bind::<Nullable<Timestamp>, _>(done_at)
                        .execute(conn)?;
                }
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn delete_backfills_except(&self, models: Vec<&'static str>) -> Result<(), DatabaseError> {
        let models = serde_json::to_string(&models)?;
        self.exec(move |conn| {
            sql_query("DELETE FROM backfill WHERE model NOT IN (SELECT value FROM json_each(?1))").bind::<Text, _>(models).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_banned_file_unavailable(&self, sticker_id: String) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query("UPDATE banned_sticker SET file_unavailable = 1 WHERE id = ?1").bind::<Text, _>(sticker_id).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn count_waiting_jobs(&self) -> Result<Vec<(i32, i32, i64)>, DatabaseError> {
        #[derive(QueryableByName)]
        struct Row {
            #[diesel(sql_type = Integer)]
            kind: i32,
            #[diesel(sql_type = Integer)]
            priority: i32,
            #[diesel(sql_type = BigInt)]
            count: i64,
        }
        self.exec(|conn| {
            let rows = sql_query("SELECT kind, priority, count(*) AS count FROM job GROUP BY kind, priority").load::<Row>(conn)?;
            Ok(rows.into_iter().map(|r| (r.kind, r.priority, r.count)).collect())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delays_double_up_to_an_hour() {
        let minutes: Vec<i64> = (1..=MAX_ATTEMPTS).map(|a| retry_delay(a).num_minutes()).collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 60, 60, 60, 60]);
    }
}
