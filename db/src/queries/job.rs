use chrono::{NaiveDateTime, TimeDelta};
use diesel::{
    prelude::*,
    sql_types::{BigInt, Integer, Nullable, Text, Timestamp},
};
use telegram::UserId;

use crate::StickerType;

use super::{
    super::{
        DatabaseError,
        schema::{backfill, banned_sticker, bot_state, job, sticker_file, sticker_set, tag, tag_alias},
        sql_query,
    },
    Database,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum JobKind {
    Fetch = 0,
    Embed = 1,
    EdgePoint = 2,
    EmbedTag = 3,
    EmbedBanned = 4,
    Dedupe = 5,
    RescoreSet = 6,
    EmbedPicture = 7,
}

impl JobKind {
    pub const ALL: [Self; 8] = [
        Self::Fetch,
        Self::Embed,
        Self::EdgePoint,
        Self::EmbedTag,
        Self::EmbedBanned,
        Self::Dedupe,
        Self::RescoreSet,
        Self::EmbedPicture,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Embed => "embed",
            Self::EdgePoint => "edge_point",
            Self::EmbedTag => "embed_tag",
            Self::EmbedBanned => "embed_banned",
            Self::Dedupe => "dedupe",
            Self::RescoreSet => "rescore_set",
            Self::EmbedPicture => "embed_picture",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i32)]
pub enum Priority {
    Person = 1,
    New = 2,
    Maintenance = 3,
    Backfill = 4,
}

impl Priority {
    const fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Person,
            2 => Self::New,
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
    pub user_id: Option<UserId>,
    pub telegram_pack_id: Option<i64>,
    pub attempts: i64,
    pub version: i64,
}

#[derive(Queryable, QueryableByName, Selectable)]
#[diesel(table_name = job)]
struct JobRow {
    id: i64,
    kind: i64,
    target: String,
    model: String,
    priority: i64,
    user_id: Option<UserId>,
    telegram_pack_id: Option<i64>,
    attempts: i64,
    version: i64,
    turn: i64,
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
         OR f.allowed_at IS NOT NULL OR f.hide_marked_at IS NOT NULL
     ) ORDER BY id LIMIT ?2",
    "SELECT id FROM sticker_file f WHERE id > ?1 AND NOT file_unavailable AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = f.id)
     ORDER BY id LIMIT ?2",
];

pub const MAX_ATTEMPTS: i64 = 10;

#[must_use]
pub fn retry_delay(attempts: i64) -> TimeDelta {
    TimeDelta::minutes(1 << (attempts - 1).clamp(0, 6)).min(TimeDelta::hours(1))
}

impl Database {
    fn assert_current_model(&self, kind: JobKind, model: &str) {
        assert!(
            matches!(kind, JobKind::Fetch | JobKind::EdgePoint) || self.current_models.contains(&model),
            "{kind:?} job queued for {model}, not a current model"
        );
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn queue_job(
        &self,
        kind: JobKind,
        target: String,
        model: &'static str,
        priority: Priority,
        user_id: Option<UserId>,
        telegram_pack_id: Option<i64>,
        now: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        self.assert_current_model(kind, model);
        self.exec_write(move |conn| {
            sql_query(
                "INSERT INTO job (kind, target, model, priority, user_id, telegram_pack_id, not_before, created_at, turn)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7,
                    CASE WHEN ?4 = 1 OR ?5 IS NOT NULL THEN (SELECT count(*) FROM job e WHERE e.kind = ?1 AND e.priority = ?4 AND e.user_id IS ?5) ELSE 0 END)
                 ON CONFLICT (kind, target, model) DO UPDATE SET
                    user_id = CASE WHEN excluded.priority < job.priority THEN excluded.user_id ELSE job.user_id END,
                    turn = CASE WHEN excluded.priority < job.priority THEN excluded.turn ELSE job.turn END,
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
    pub async fn next_job(
        &self,
        kinds: &[JobKind],
        models: &[&str],
        skip: &[i64],
        now: NaiveDateTime,
    ) -> Result<Option<Job>, DatabaseError> {
        Ok(self.next_jobs(kinds, models, skip, now, 1).await?.pop())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn next_jobs(
        &self,
        kinds: &[JobKind],
        models: &[&str],
        skip: &[i64],
        now: NaiveDateTime,
        limit: i64,
    ) -> Result<Vec<Job>, DatabaseError> {
        let skip = skip.to_vec();
        let pairs = kinds
            .iter()
            .flat_map(|kind| models.iter().map(move |model| (*kind as i64, (*model).to_owned())))
            .collect::<Vec<_>>();
        self.exec(move |conn| {
            let mut rows: Vec<JobRow> = vec![];
            for (kind, model) in pairs {
                rows.extend(
                    job::table
                        .filter(
                            job::kind
                                .eq(kind)
                                .and(job::model.eq(model))
                                .and(job::not_before.le(now))
                                .and(job::id.ne_all(&skip)),
                        )
                        .order_by((job::priority, job::turn, job::id))
                        .limit(limit)
                        .select(JobRow::as_select())
                        .load::<JobRow>(conn)?,
                );
            }
            rows.sort_by_key(|row| (row.priority, row.turn, row.id));
            rows.truncate(usize::try_from(limit)?);
            Ok(rows
                .into_iter()
                .map(|row| Job {
                    id: row.id,
                    kind: JobKind::ALL
                        .into_iter()
                        .find(|kind| *kind as i64 == row.kind)
                        .unwrap_or(JobKind::Fetch),
                    target: row.target,
                    model: row.model,
                    priority: Priority::from_i64(row.priority),
                    user_id: row.user_id,
                    telegram_pack_id: row.telegram_pack_id,
                    attempts: row.attempts,
                    version: row.version,
                })
                .collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn backfill_done(&self, model: &'static str) -> Result<bool, DatabaseError> {
        self.exec(move |conn| {
            Ok(diesel::select(diesel::dsl::exists(backfill::table.find(model).filter(backfill::done_at.is_not_null())))
                .get_result(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn finish_job(&self, job: &Job) -> Result<(), DatabaseError> {
        let (id, version) = (job.id, job.version);
        self.exec_write(move |conn| {
            diesel::delete(job::table.filter(job::id.eq(id).and(job::version.eq(version)))).execute(conn)?;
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
        self.assert_current_model(kind, model);
        let targets = serde_json::to_string(&targets)?;
        self.exec_write(move |conn| {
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

    #[tracing::instrument(skip(self, files), err(Debug))]
    pub async fn queue_set_rescores(
        &self,
        files: Vec<String>,
        model: &'static str,
        priority: Priority,
    ) -> Result<(), DatabaseError> {
        self.assert_current_model(JobKind::RescoreSet, model);
        self.exec_write(move |conn| Ok(queue_set_rescores(conn, &files, model, priority)?))
            .await
    }

    #[tracing::instrument(skip(self, job), err(Debug))]
    pub async fn due_jobs_like(
        &self,
        job: &Job,
        skip: &[i64],
        now: NaiveDateTime,
        limit: i64,
    ) -> Result<Vec<(i64, String)>, DatabaseError> {
        let (kind, model, id, skip) = (job.kind as i64, job.model.clone(), job.id, skip.to_vec());
        self.exec(move |conn| {
            Ok(job::table
                .filter(
                    job::kind
                        .eq(kind)
                        .and(job::model.eq(model))
                        .and(job::id.ne(id))
                        .and(job::not_before.le(now))
                        .and(job::id.ne_all(skip)),
                )
                .order_by((job::priority, job::id))
                .limit(limit)
                .select((job::id, job::target))
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn waiting_targets(&self, kind: JobKind, model: &'static str) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            Ok(job::table
                .filter(job::kind.eq(kind as i64).and(job::model.eq(model)))
                .select(job::target)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self, names), err(Debug))]
    pub async fn tag_and_alias_names(&self, names: Option<Vec<String>>) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            let mut tags = tag::table.select(tag::id).into_boxed();
            let mut aliases = tag_alias::table.select(tag_alias::alias).into_boxed();
            if let Some(names) = names {
                tags = tags.filter(tag::id.eq_any(names.clone()));
                aliases = aliases.filter(tag_alias::alias.eq_any(names));
            }
            Ok(tags.union(aliases).load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn delete_job(&self, id: i64) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            diesel::delete(job::table.find(id)).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn retry_job(&self, id: i64, attempts: i64, not_before: NaiveDateTime) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            diesel::update(job::table.find(id))
                .set((job::attempts.eq(attempts), job::not_before.eq(not_before)))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn queue_due_refetches(&self, now: NaiveDateTime) -> Result<usize, DatabaseError> {
        self.exec_write(move |conn| {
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
    pub async fn set_sticker_count(&self, set_id: String, count: i64) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            Ok(diesel::update(sticker_set::table.find(set_id))
                .set(sticker_set::sticker_count.eq(count))
                .execute(conn)
                .map(|_| ())?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_fetched(&self, set_id: String, changed: bool, now: NaiveDateTime) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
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
        self.exec_write(move |conn| {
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
        self.exec_write(move |conn| {
            diesel::update(sticker_file::table.find(file_id))
                .set(sticker_file::file_unavailable.eq(unavailable))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn is_file_unavailable(&self, file_id: String) -> Result<bool, DatabaseError> {
        self.exec(move |conn| {
            Ok(diesel::select(diesel::dsl::exists(
                sticker_file::table.find(file_id).filter(sticker_file::file_unavailable),
            ))
            .get_result(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn backfill_step(
        &self,
        model: &'static str,
        queued: i64,
        now: NaiveDateTime,
    ) -> Result<bool, DatabaseError> {
        self.assert_current_model(JobKind::Embed, model);
        if let Some(waiting) = self
            .exec(move |conn| Ok::<_, DatabaseError>(backfill_idle(conn, model, queued)?))
            .await?
        {
            return Ok(waiting);
        }
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                diesel::insert_or_ignore_into(backfill::table)
                    .values(backfill::model.eq(model))
                    .execute(conn)?;
                let waiting: i64 = job::table
                    .filter(job::kind.eq_any([JobKind::Embed as i64, JobKind::EmbedBanned as i64]))
                    .filter(job::model.eq(model).and(job::priority.eq(Priority::Backfill as i64)))
                    .count()
                    .get_result(conn)?;
                let mut room = queued - waiting;
                loop {
                    let (pass, cursor, done_at): (i64, String, Option<NaiveDateTime>) = backfill::table
                        .find(model)
                        .select((backfill::pass, backfill::cursor, backfill::done_at))
                        .first(conn)?;
                    if done_at.is_some() {
                        return Ok(false);
                    }
                    if room <= 0 {
                        return Ok(true);
                    }
                    let ids: Vec<Id> = sql_query(BACKFILL_PASSES[usize::try_from(pass)?])
                        .bind::<Text, _>(cursor)
                        .bind::<BigInt, _>(room)
                        .load(conn)?;
                    let kind = if pass == 0 {
                        JobKind::EmbedBanned
                    } else {
                        JobKind::Embed
                    };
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
                        Some(last) if i64::try_from(ids.len())? == room => (pass, last.id.clone(), None),
                        _ if pass < 2 => (pass + 1, String::new(), None),
                        _ => (pass, String::new(), Some(now)),
                    };
                    room -= i64::try_from(ids.len())?;
                    diesel::update(backfill::table.find(model))
                        .set((backfill::pass.eq(pass), backfill::cursor.eq(cursor), backfill::done_at.eq(done_at)))
                        .execute(conn)?;
                }
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn restart_dedupe_pass(&self) -> Result<i64, DatabaseError> {
        self.exec_write(|conn| {
            diesel::update(bot_state::table)
                .set((bot_state::dedupe_cursor.eq(""), bot_state::dedupe_done_at.eq(None::<NaiveDateTime>)))
                .execute(conn)?;
            Ok(sticker_file::table
                .filter(sticker_file::sticker_type.eq(StickerType::Static))
                .count()
                .get_result(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn dedupe_pass_step(
        &self,
        model: &'static str,
        queued: i64,
        now: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        self.assert_current_model(JobKind::Dedupe, model);
        if self
            .exec(move |conn| Ok::<_, DatabaseError>(dedupe_room(conn, queued)?.is_none()))
            .await?
        {
            return Ok(());
        }
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                let Some((cursor, room)) = dedupe_room(conn, queued)? else {
                    return Ok(());
                };
                let ids: Vec<String> = sticker_file::table
                    .filter(sticker_file::id.gt(&cursor))
                    .filter(sticker_file::sticker_type.eq(StickerType::Static))
                    .order_by(sticker_file::id)
                    .limit(room)
                    .select(sticker_file::id)
                    .load(conn)?;
                sql_query(
                    "INSERT OR IGNORE INTO job (kind, target, model, priority, not_before, created_at)
                     SELECT ?1, value, ?2, ?3, ?4, ?4 FROM json_each(?5)",
                )
                .bind::<Integer, _>(JobKind::Dedupe as i32)
                .bind::<Text, _>(model)
                .bind::<Integer, _>(Priority::Backfill as i32)
                .bind::<Timestamp, _>(now)
                .bind::<Text, _>(serde_json::to_string(&ids)?)
                .execute(conn)?;
                match ids.last() {
                    Some(last) if i64::try_from(ids.len())? == room => diesel::update(bot_state::table)
                        .set(bot_state::dedupe_cursor.eq(last))
                        .execute(conn)?,
                    _ => diesel::update(bot_state::table)
                        .set((bot_state::dedupe_cursor.eq(None::<String>), bot_state::dedupe_done_at.eq(now)))
                        .execute(conn)?,
                };
                Ok(())
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn delete_backfills_except(&self, models: Vec<&'static str>) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            diesel::delete(backfill::table.filter(backfill::model.ne_all(models))).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_banned_file_unavailable(&self, sticker_id: String) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            diesel::update(banned_sticker::table.find(sticker_id))
                .set(banned_sticker::file_unavailable.eq(true))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn count_waiting_jobs(&self) -> Result<Vec<(i64, i64, i64)>, DatabaseError> {
        self.exec(|conn| {
            Ok(job::table
                .group_by((job::kind, job::priority))
                .select((job::kind, job::priority, diesel::dsl::count_star()))
                .load(conn)?)
        })
        .await
    }
}

fn backfill_idle(conn: &mut SqliteConnection, model: &str, queued: i64) -> QueryResult<Option<bool>> {
    let Some(done_at) = backfill::table
        .find(model)
        .select(backfill::done_at)
        .first::<Option<NaiveDateTime>>(conn)
        .optional()?
    else {
        return Ok(None);
    };
    if done_at.is_some() {
        return Ok(Some(false));
    }
    let waiting: i64 = job::table
        .filter(job::kind.eq_any([JobKind::Embed as i64, JobKind::EmbedBanned as i64]))
        .filter(job::model.eq(model).and(job::priority.eq(Priority::Backfill as i64)))
        .count()
        .get_result(conn)?;
    Ok((queued - waiting <= 0).then_some(true))
}

fn dedupe_room(conn: &mut SqliteConnection, queued: i64) -> QueryResult<Option<(String, i64)>> {
    let Some(cursor): Option<String> = bot_state::table.select(bot_state::dedupe_cursor).first(conn)? else {
        return Ok(None);
    };
    let waiting: i64 = job::table
        .filter(job::kind.eq(JobKind::Dedupe as i64))
        .count()
        .get_result(conn)?;
    let room = queued - waiting;
    Ok((room > 0).then_some((cursor, room)))
}

pub(super) fn queue_set_rescores(
    conn: &mut SqliteConnection,
    files: &[String],
    model: &str,
    priority: Priority,
) -> QueryResult<()> {
    sql_query(
        "INSERT OR REPLACE INTO job (kind, target, model, priority, not_before, created_at)
         SELECT DISTINCT ?1, s.sticker_set_id, ?2,
             min(?3, coalesce((SELECT j.priority FROM job j WHERE j.kind = ?1 AND j.target = s.sticker_set_id AND j.model = ?2), ?3)),
             CURRENT_TIMESTAMP, CURRENT_TIMESTAMP
         FROM sticker s WHERE s.sticker_file_id IN (SELECT value FROM json_each(?4))",
    )
    .bind::<Integer, _>(JobKind::RescoreSet as i32)
    .bind::<Text, _>(model)
    .bind::<Integer, _>(priority as i32)
    .bind::<Text, _>(serde_json::to_string(files).unwrap_or_default())
    .execute(conn)?;
    Ok(())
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
