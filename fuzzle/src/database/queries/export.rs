use crate::util::StickerFileId;
use crate::util::StickerId;
use crate::util::StickerSetId;

use super::super::schema::*;
use super::Database;
use super::DatabaseError;
use diesel::prelude::*;
use tracing::warn;

impl Database {
    /// returns (sticker_file_id, tag)
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn export_file_tagged_tag_relationships(
        &self,
    ) -> Result<Vec<(StickerFileId, String)>, DatabaseError> {
        #[derive(diesel::QueryableByName)]
        struct Row {
            #[diesel(sql_type = diesel::sql_types::Text)]
            sticker_file_id: String,
            #[diesel(sql_type = diesel::sql_types::Text)]
            tag: String,
        }
        self.exec(move |conn| {
            let rows: Vec<Row> = crate::database::sql_query(super::sticker_tagging::expanded_tags!("")).load(conn)?;
            Ok(rows.into_iter().map(|row| (StickerFileId::from(row.sticker_file_id), row.tag)).collect())
        })
        .await
    }

    /// returns (sticker_id, sticker_file_id)
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn export_sticker_is_a_file_relationship(
        &self,
    ) -> Result<Vec<(StickerId, StickerFileId)>, DatabaseError> {
        self
            .exec(move |conn| {
                Ok(sticker::table
                    .select((sticker::id, sticker::sticker_file_id))
                    .load(conn)?)
            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn export_set_contains_sticker_relationship(
        &self,
    ) -> Result<Vec<(StickerSetId, StickerId)>, DatabaseError> {
        self
            .exec(move |conn| {
                Ok(sticker::table
                    .select((sticker::sticker_set_id, sticker::id))
                    .load(conn)?)
            })
            .await
    }
}
