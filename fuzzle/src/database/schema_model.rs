use diesel::{
    backend::Backend, deserialize::FromSqlRow, expression::AsExpression, prelude::*, serialize::{self, IsNull}, sqlite::Sqlite
};
use enum_primitive_derive::Primitive;
use num_traits::{FromPrimitive, ToPrimitive};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fmt::Debug,
    ops::{Deref, DerefMut},
};

use telegram::{ChatId, TelegramFileId, UserId};

use crate::{database::BanReason, tags::Category, util::{StickerFileId, StickerId, StickerSetId}};

use super::{schema, DatabaseError, DialogState, ModerationTaskDetails, ModerationTaskStatus, StickerType, StringVec, UserSettings};

#[derive(Queryable, Selectable)]
#[diesel(table_name = schema::sticker_file)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct StickerFile {
    pub id: StickerFileId,
    pub created_at: chrono::NaiveDateTime,
    pub tags_locked_by_user_id: Option<UserId>,
    pub thumbnail_file_id: Option<TelegramFileId>,
    pub sticker_type: StickerType,
}

#[derive(Queryable, QueryableByName, Selectable, Debug, Clone)]
#[diesel(table_name = schema::banned_sticker)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct BannedSticker {
    pub id: StickerId,
    pub sticker_set_id: StickerSetId,
    pub telegram_file_identifier: TelegramFileId,
    pub sticker_file_id: StickerFileId,
    pub thumbnail_file_id: Option<TelegramFileId>,
    pub sticker_type: StickerType,
    pub clip_max_match_distance: f32,
    pub ban_reason: BanReason,
    pub created_at: chrono::NaiveDateTime,
}

#[derive(Queryable, Selectable, QueryableByName)]
#[diesel(table_name = schema::sticker_set)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct StickerSet {
    pub id: StickerSetId,
    pub title: Option<String>,
    pub last_fetched: Option<chrono::NaiveDateTime>,
    pub created_at: chrono::NaiveDateTime,
    pub added_by_user_id: Option<UserId>,
    pub created_by_user_id: Option<UserId>,
    pub telegram_pack_id: Option<i64>,
}

impl StickerSet {
    pub fn title_or_id(&self) -> String {
        self.title.clone().unwrap_or_else(|| self.id.to_string())
    }
}

#[derive(Queryable, Selectable, Debug, Clone)]
#[diesel(table_name = schema::user)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct User {
    pub id: UserId,
    pub blacklist: StringVec,
    pub can_tag_stickers: bool,
    pub can_tag_sets: bool,
    pub created_at: chrono::NaiveDateTime,
    pub settings: Option<UserSettings>,
    pub dialog_state: Option<DialogState>,
}

#[derive(Queryable, QueryableByName, Selectable, Debug, Clone)]
#[diesel(table_name = schema::sticker)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct Sticker {
    pub id: StickerId,
    pub sticker_set_id: StickerSetId,
    pub telegram_file_identifier: TelegramFileId,
    pub sticker_file_id: StickerFileId,
    pub emoji: Option<String>, // TODO: custom `Emoji` type?
    pub created_at: chrono::NaiveDateTime,
}

#[derive(Queryable, Selectable, Debug, Clone)]
#[diesel(table_name = schema::sticker_file_tag)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
#[diesel(primary_key(sticker_file_id, tag))]
pub struct StickerFileTag {
    pub sticker_file_id: StickerFileId,
    pub tag: String,
    pub created_at: chrono::NaiveDateTime,
}

#[derive(Queryable, Selectable, Debug, Clone)]
#[diesel(table_name = schema::sticker_user)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
#[diesel(primary_key(sticker_id, user_id))]
pub struct StickerUser {
    pub sticker_id: StickerId,
    pub user_id: UserId,
    pub is_favorite: bool,
    pub last_used: chrono::NaiveDateTime,
}

#[derive(Queryable, Selectable, Debug, Clone)]
#[diesel(table_name = schema::tag)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct Tag {
    pub id: String,
    pub category: Category,
    pub created_by_user_id: Option<UserId>,
    pub created_at: chrono::NaiveDateTime,
    pub linked_channel_id: Option<ChatId>,
    pub linked_user_id: Option<UserId>,
    pub aliases: Option<StringVec>,
    pub implications: Option<StringVec>,
}

#[derive(Queryable, Selectable, Debug, Clone, QueryableByName)]
#[diesel(table_name = schema::moderation_task)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct ModerationTask {
    pub id: i64,
    pub created_at: chrono::NaiveDateTime,
    pub created_by_user_id: UserId,
    pub details: ModerationTaskDetails,
    pub completion_status: ModerationTaskStatus,
}
