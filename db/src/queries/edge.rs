use crate::{
    Sticker,
    schema::{backfill, bot_state, sticker_file},
    sql_query,
};
use chrono::NaiveDateTime;
use diesel::{
    prelude::*,
    sql_types::{BigInt, Text},
};

use super::{Database, DatabaseError};

pub struct EdgePayload {
    pub file_id: String,
    pub tags: Vec<String>,
    pub emojis: Vec<String>,
    pub created_at: i64,
    pub hidden: bool,
}

#[derive(QueryableByName)]
struct PayloadRow {
    #[diesel(sql_type = Text)]
    id: String,
    #[diesel(sql_type = BigInt)]
    created_at: i64,
    #[diesel(sql_type = Text)]
    tags: String,
    #[diesel(sql_type = Text)]
    emojis: String,
    #[diesel(sql_type = diesel::sql_types::Bool)]
    hidden: bool,
}

impl Database {
    #[tracing::instrument(skip(self, file_ids), err(Debug))]
    pub async fn get_edge_payloads(&self, file_ids: Vec<String>) -> Result<Vec<EdgePayload>, DatabaseError> {
        let file_ids = serde_json::to_string(&file_ids)?;
        self.exec(move |conn| {
            let rows: Vec<PayloadRow> = sql_query(
                "SELECT f.id, unixepoch(f.created_at) AS created_at,
                     (SELECT json_group_array(tag) FROM sticker_file_tag WHERE sticker_file_id = f.id) AS tags,
                     (SELECT json_group_array(DISTINCT emoji) FROM sticker WHERE sticker_file_id = f.id AND emoji IS NOT NULL) AS emojis,
                     f.hidden
                 FROM sticker_file f
                 WHERE f.id IN (SELECT value FROM json_each(?1)) AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = f.id)",
            )
            .bind::<Text, _>(file_ids)
            .load(conn)?;
            rows.into_iter()
                .map(|row| {
                    Ok(EdgePayload {
                        file_id: row.id,
                        tags: serde_json::from_str(&row.tags)?,
                        emojis: serde_json::from_str(&row.emojis)?,
                        created_at: row.created_at,
                        hidden: row.hidden,
                    })
                })
                .collect()
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn next_edge_payload_files(&self, limit: i64) -> Result<Option<Vec<String>>, DatabaseError> {
        self.exec(move |conn| {
            let (cursor, done_at): (Option<String>, Option<NaiveDateTime>) = bot_state::table
                .select((bot_state::edge_payload_cursor, bot_state::edge_payload_done_at))
                .first(conn)?;
            if done_at.is_some() {
                return Ok(None);
            }
            Ok(Some(
                sticker_file::table
                    .filter(sticker_file::id.gt(cursor.unwrap_or_default()))
                    .order_by(sticker_file::id)
                    .limit(limit)
                    .select(sticker_file::id)
                    .load(conn)?,
            ))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_edge_payload_cursor(
        &self,
        cursor: Option<String>,
        now: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            match cursor {
                Some(cursor) => diesel::update(bot_state::table)
                    .set(bot_state::edge_payload_cursor.eq(cursor))
                    .execute(conn)?,
                None => diesel::update(bot_state::table)
                    .set(bot_state::edge_payload_done_at.eq(now))
                    .execute(conn)?,
            };
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn restart_edge_backfills(&self) -> Result<(), DatabaseError> {
        self.exec_write(|conn| {
            diesel::update(bot_state::table)
                .set((
                    bot_state::edge_payload_cursor.eq(None::<String>),
                    bot_state::edge_payload_done_at.eq(None::<NaiveDateTime>),
                ))
                .execute(conn)?;
            diesel::delete(backfill::table).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self, file_ids), err(Debug))]
    pub async fn get_first_stickers(&self, file_ids: Vec<String>) -> Result<Vec<Sticker>, DatabaseError> {
        let json = serde_json::to_string(&file_ids)?;
        let stickers: Vec<Sticker> = self
            .exec(move |conn| {
                Ok::<_, DatabaseError>(
                    sql_query(
                        "SELECT * FROM sticker WHERE rowid IN (
                             SELECT min(rowid) FROM sticker WHERE sticker_file_id IN (SELECT value FROM json_each(?1)) GROUP BY sticker_file_id
                         )",
                    )
                    .bind::<Text, _>(json)
                    .load(conn)?,
                )
            })
            .await?;
        Ok(file_ids
            .iter()
            .filter_map(|file| {
                stickers
                    .iter()
                    .find(|sticker| *sticker.sticker_file_id == **file)
                    .cloned()
            })
            .collect())
    }
}
