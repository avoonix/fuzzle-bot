use chrono::{NaiveDateTime, TimeDelta};
use diesel::{
    prelude::*,
    sql_query,
    sql_types::{BigInt, Integer, Nullable, Text, Timestamp},
};

use super::{super::DatabaseError, Database};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum JobKind {
    Fetch = 0,
    Embed = 1,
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
    pub target: String,
    pub model: String,
    pub priority: Priority,
    pub user_id: Option<i64>,
    pub telegram_pack_id: Option<i64>,
    pub attempts: i32,
}

#[derive(QueryableByName)]
struct JobRow {
    #[diesel(sql_type = BigInt)]
    id: i64,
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
}

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = BigInt)]
    count: i64,
}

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
    pub async fn next_job(&self, kind: JobKind, now: NaiveDateTime) -> Result<Option<Job>, DatabaseError> {
        self.exec(move |conn| {
            let person = sql_query(
                "SELECT id, target, model, priority, user_id, telegram_pack_id, attempts FROM job j
                 WHERE kind = ?1 AND priority = 1 AND not_before <= ?2
                 ORDER BY (SELECT count(*) FROM job e WHERE e.kind = j.kind AND e.priority = 1 AND e.user_id IS j.user_id AND e.id < j.id), id
                 LIMIT 1",
            )
            .bind::<Integer, _>(kind as i32)
            .bind::<Timestamp, _>(now)
            .get_result::<JobRow>(conn)
            .optional()?;
            let row = match person {
                Some(row) => Some(row),
                None => sql_query(
                    "SELECT id, target, model, priority, user_id, telegram_pack_id, attempts FROM job
                     WHERE kind = ?1 AND not_before <= ?2 ORDER BY priority, id LIMIT 1",
                )
                .bind::<Integer, _>(kind as i32)
                .bind::<Timestamp, _>(now)
                .get_result::<JobRow>(conn)
                .optional()?,
            };
            Ok(row.map(|row| Job {
                id: row.id,
                target: row.target,
                model: row.model,
                priority: Priority::from_i32(row.priority),
                user_id: row.user_id,
                telegram_pack_id: row.telegram_pack_id,
                attempts: row.attempts,
            }))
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
