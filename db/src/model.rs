use crate::Category;
use crate::{StickerFileId, StickerId, StickerSetId};
use chrono::Duration;
use diesel::{
    backend::Backend,
    deserialize::{self, FromSqlRow},
    expression::AsExpression,
    prelude::*,
    serialize::{self, IsNull},
    sqlite::Sqlite,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::{
    fmt::Debug,
    ops::{Deref, DerefMut},
};
use telegram::{ChatId, UserId};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PopularTag {
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Serialize, Deserialize, Copy, Clone, Default)]
pub struct UserStats {
    pub added_tags: i64,
    pub removed_tags: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Stats {
    pub sets: i64,
    pub stickers: i64,
    pub taggings: i64,
    pub tagged_stickers: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct PersonalStats {
    pub favorites: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct AdminStats {
    pub number_of_sets_fetched_in_24_hours: i64,
    pub least_recently_fetched_set_age: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct FullUserStats {
    pub total_tagged: i64,
    pub total_untagged: i64,
    pub tagged_24hrs: i64,
    pub untagged_24hrs: i64,
    pub sets: HashMap<String, AddedRemoved>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AddedRemoved {
    pub added: i64,
    pub removed: i64,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct UserSettings {
    pub order: Option<StickerOrder>,
}

impl UserSettings {
    pub fn order(&self) -> StickerOrder {
        self.order.unwrap_or_default()
    }
}

crate::int_enum! {
    #[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq, Copy)]
    #[serde(into = "i64", try_from = "i64")]
    pub enum StickerOrder {
        #[default]
        LatestFirst = 0,
        Random = 1,
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StickerIdStickerFileId {
    pub sticker_id: StickerId,
    pub sticker_file_id: StickerFileId,
}

macro_rules! json_wrapper {
    ($wrapper:ident, $wrappee:ty) => {
        #[derive(AsExpression, FromSqlRow, Debug, Clone, Serialize, Deserialize)]
        #[diesel(sql_type = diesel::sql_types::Text)]
        pub struct $wrapper($wrappee);

        impl Deref for $wrapper {
            type Target = $wrappee;

            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl DerefMut for $wrapper {
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0
            }
        }

        impl $wrapper {
            pub fn into_inner(self) -> $wrappee {
                self.0
            }
        }

        impl From<$wrappee> for $wrapper {
            fn from(value: $wrappee) -> Self {
                Self(value)
            }
        }
    };
}

json_wrapper!(StringVec, Vec<String>);

macro_rules! impl_json {
    ($type_name:ty) => {
        impl serialize::ToSql<diesel::sql_types::Text, Sqlite> for $type_name
        where
            String: serialize::ToSql<diesel::sql_types::Text, Sqlite>,
        {
            fn to_sql<'b>(&'b self, out: &mut serialize::Output<'b, '_, Sqlite>) -> serialize::Result {
                let serialized = serde_json::to_string(&self)?;
                out.set_value(serialized);
                Ok(IsNull::No)
            }
        }

        impl deserialize::FromSql<diesel::sql_types::Text, Sqlite> for $type_name
        where
            String: deserialize::FromSql<diesel::sql_types::Text, Sqlite>,
        {
            fn from_sql(bytes: <Sqlite as Backend>::RawValue<'_>) -> deserialize::Result<Self> {
                let string_value = <String as deserialize::FromSql<diesel::sql_types::Text, Sqlite>>::from_sql(bytes)?;
                Ok(serde_json::from_str(&string_value)?)
            }
        }
    };
}

#[derive(Debug, Serialize, Deserialize, Clone, AsExpression, FromSqlRow)]
#[diesel(sql_type = diesel::sql_types::Text)]
pub enum ModerationTaskDetails {
    CreateTag {
        tag_id: String,
        linked_channel: Option<ChatId>,
        linked_user: Option<UserId>,
        category: Category,
        example_sticker_id: Vec<StickerId>,
        aliases: Vec<String>,
        implications: Vec<String>,
    },
    ReportStickerSet {
        set_id: StickerSetId,
        reason: ReportReason,
    },
}

crate::int_enum! {
    #[derive(Debug, PartialEq, Eq, Clone, Copy, Serialize, Deserialize)]
    pub enum ReportReason {
        Other = 0,
        NotFurry = 1,
    }
}

impl ReportReason {
    pub const fn get_title(&self) -> &'static str {
        match self {
            Self::Other => "Other Reason",
            Self::NotFurry => "Not Furry",
        }
    }

    pub const fn get_description(&self) -> &'static str {
        match self {
            Self::Other => "My concern isn't listed",
            Self::NotFurry => "Set does not (mostly) contain furry stickers",
        }
    }
}

impl_json!(UserSettings);
impl_json!(ModerationTaskDetails);
impl_json!(StringVec);
impl_json!(DialogState);

crate::int_enum! {
    #[derive(PartialEq, Eq, Debug, Copy, Clone, AsExpression, FromSqlRow)]
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub enum StickerType {
        Animated = 0,
        Video = 1,
        Static = 2,
    }
}

crate::int_enum! {
    #[derive(PartialEq, Eq, Debug, Copy, Clone, AsExpression, FromSqlRow)]
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub enum BanReason {
        Manual = 0,
        Automatic = 1,
        Confirmed = 2,
        Classifier = 3,
    }
}

crate::int_enum! {
    #[derive(PartialEq, Eq, Debug, Copy, Clone, AsExpression, FromSqlRow)]
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub enum UsernameKind {
        User = 0,
        Channel = 1,
    }
}

macro_rules! impl_enum {
    ($type_name:ty) => {
        impl serialize::ToSql<diesel::sql_types::BigInt, Sqlite> for $type_name
        where
            i64: serialize::ToSql<diesel::sql_types::BigInt, Sqlite>,
        {
            fn to_sql<'b>(&'b self, out: &mut serialize::Output<'b, '_, Sqlite>) -> serialize::Result {
                let serialized = i64::from(*self);
                out.set_value(serialized);
                Ok(IsNull::No)
            }
        }

        impl<B: Backend> deserialize::FromSql<diesel::sql_types::BigInt, B> for $type_name
        where
            i64: deserialize::FromSql<diesel::sql_types::BigInt, B>,
        {
            fn from_sql(bytes: <B as Backend>::RawValue<'_>) -> deserialize::Result<Self> {
                let i64_value = <i64 as deserialize::FromSql<diesel::sql_types::BigInt, B>>::from_sql(bytes)?;
                Ok(Self::try_from(i64_value)?)
            }
        }
    };
}

impl_enum!(StickerType);
impl_enum!(Category);
impl_enum!(ModerationTaskStatus);
impl_enum!(UsernameKind);
impl_enum!(BanReason);

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub enum DialogState {
    #[default]
    Normal,
    ContinuousTag(ContinuousTag),
    StickerRecommender {
        #[serde(default)]
        positive_sticker_id: Vec<StickerId>,
        #[serde(default)]
        negative_sticker_id: Vec<StickerId>,
    },
    TagCreator(TagCreator),
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ContinuousTag {
    #[serde(default)]
    pub add_tags: Vec<String>,
    #[serde(default)]
    pub remove_tags: Vec<String>,
    #[serde(default)]
    pub already_recommended_sticker_file_ids: Vec<StickerFileId>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct TagCreator {
    pub tag_id: String,

    #[serde(default)]
    pub linked_channel: Option<ChatId>,
    #[serde(default)]
    pub linked_user: Option<UserId>,

    #[serde(default)]
    pub category: Option<Category>,
    #[serde(default)]
    pub example_sticker_id: Vec<StickerId>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(QueryableByName, Debug, Clone)]
pub struct StickerChange {
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub sticker_id: StickerId,
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub sticker_set_id: StickerSetId,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub today: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub this_week: i64,
}

#[derive(QueryableByName, Debug, Clone)]
pub struct UserStickerStat {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub user_id: UserId,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub set_count: i64,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    pub username: Option<String>,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    pub linked_tag: Option<String>,
}

#[derive(Debug)]
pub struct AggregatedUserStats {
    pub unique_sticker_owners: i64,
}

crate::int_enum! {
    #[derive(PartialEq, Eq, Debug, Copy, Clone, AsExpression, FromSqlRow)]
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub enum ModerationTaskStatus {
        Pending = 0,
        Completed = 1,
        Cancelled = 2,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    Bad,
    Good,
    Hide,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_dialog_states_without_fields_get_defaults() {
        for (stored, expected) in [
            (r#""Normal""#, DialogState::Normal),
            (r#"{"ContinuousTag":{}}"#, DialogState::ContinuousTag(ContinuousTag::default())),
            (
                r#"{"StickerRecommender":{}}"#,
                DialogState::StickerRecommender {
                    positive_sticker_id: vec![],
                    negative_sticker_id: vec![],
                },
            ),
            (
                r#"{"TagCreator":{"tag_id":"fox"}}"#,
                DialogState::TagCreator(TagCreator {
                    tag_id: "fox".to_owned(),
                    ..TagCreator::default()
                }),
            ),
        ] {
            let state: DialogState = serde_json::from_str(stored).expect("stored dialog state");
            assert_eq!(format!("{state:?}"), format!("{expected:?}"));
        }
    }
}
