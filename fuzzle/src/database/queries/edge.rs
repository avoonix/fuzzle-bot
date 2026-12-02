use diesel::{
    prelude::*,
    sql_types::{BigInt, Nullable, Text, Timestamp},
};
use chrono::NaiveDateTime;
use search::StickerPayload;

use crate::database::{BatchExecute, Sticker, sql_query};

use super::{Database, DatabaseError};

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
}

#[derive(QueryableByName)]
struct Id {
    #[diesel(sql_type = Text)]
    id: String,
}

#[derive(QueryableByName)]
struct Cursor {
    #[diesel(sql_type = Nullable<Text>)]
    cursor: Option<String>,
    #[diesel(sql_type = Nullable<Timestamp>)]
    done_at: Option<NaiveDateTime>,
}

impl Database {
    #[tracing::instrument(skip(self, file_ids), err(Debug))]
    pub async fn get_edge_payloads(&self, file_ids: Vec<String>) -> Result<Vec<StickerPayload>, DatabaseError> {
        let file_ids = serde_json::to_string(&file_ids)?;
        self.exec(move |conn| {
            let rows: Vec<PayloadRow> = sql_query(
                "SELECT f.id, unixepoch(f.created_at) AS created_at,
                     (SELECT json_group_array(tag) FROM sticker_file_tag WHERE sticker_file_id = f.id) AS tags,
                     (SELECT json_group_array(DISTINCT emoji) FROM sticker WHERE sticker_file_id = f.id AND emoji IS NOT NULL) AS emojis
                 FROM sticker_file f
                 WHERE f.id IN (SELECT value FROM json_each(?1)) AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = f.id)",
            )
            .bind::<Text, _>(file_ids)
            .load(conn)?;
            rows.into_iter()
                .map(|row| {
                    Ok(StickerPayload {
                        file_id: row.id,
                        tags: serde_json::from_str(&row.tags)?,
                        emojis: serde_json::from_str(&row.emojis)?,
                        created_at: row.created_at,
                    })
                })
                .collect()
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn next_edge_payload_files(&self, limit: i64) -> Result<Option<Vec<String>>, DatabaseError> {
        self.exec(move |conn| {
            let cursor: Cursor =
                sql_query("SELECT edge_payload_cursor AS cursor, edge_payload_done_at AS done_at FROM bot_state").get_result(conn)?;
            if cursor.done_at.is_some() {
                return Ok(None);
            }
            let ids: Vec<Id> = sql_query("SELECT id FROM sticker_file WHERE id > ?1 ORDER BY id LIMIT ?2")
                .bind::<Text, _>(cursor.cursor.unwrap_or_default())
                .bind::<BigInt, _>(limit)
                .load(conn)?;
            Ok(Some(ids.into_iter().map(|row| row.id).collect()))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_edge_payload_cursor(&self, cursor: Option<String>, now: NaiveDateTime) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            match cursor {
                Some(cursor) => sql_query("UPDATE bot_state SET edge_payload_cursor = ?1").bind::<Text, _>(cursor).execute(conn)?,
                None => sql_query("UPDATE bot_state SET edge_payload_done_at = ?1").bind::<Timestamp, _>(now).execute(conn)?,
            };
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn restart_edge_backfills(&self) -> Result<(), DatabaseError> {
        self.exec(|conn| {
            conn.batch_execute(
                "UPDATE bot_state SET edge_payload_cursor = NULL, edge_payload_done_at = NULL;
                 DELETE FROM backfill;",
            )?;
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
            .filter_map(|file| stickers.iter().find(|sticker| *sticker.sticker_file_id == **file).cloned())
            .collect())
    }
}
