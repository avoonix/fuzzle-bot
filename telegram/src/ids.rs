use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "diesel", derive(diesel::expression::AsExpression, diesel::deserialize::FromSqlRow), diesel(sql_type = diesel::sql_types::BigInt))]
#[serde(try_from = "i64", into = "i64")]
pub struct UserId(i64);

#[derive(Debug, thiserror::Error)]
#[error("invalid user id {0}")]
pub struct InvalidUserId(pub i64);

impl TryFrom<i64> for UserId {
    type Error = InvalidUserId;

    fn try_from(id: i64) -> Result<Self, Self::Error> {
        if id > 0 { Ok(Self(id)) } else { Err(InvalidUserId(id)) }
    }
}

impl From<UserId> for i64 {
    fn from(id: UserId) -> Self {
        id.0
    }
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl UserId {
    pub const fn private_chat(self) -> ChatId {
        ChatId(self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "diesel", derive(diesel::expression::AsExpression, diesel::deserialize::FromSqlRow), diesel(sql_type = diesel::sql_types::BigInt))]
#[serde(transparent)]
pub struct ChatId(pub i64);

impl ChatId {
    pub fn as_user(self) -> Option<UserId> {
        UserId::try_from(self.0).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageId(pub i32);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "diesel", derive(diesel::expression::AsExpression, diesel::deserialize::FromSqlRow), diesel(sql_type = diesel::sql_types::Text))]
#[serde(transparent)]
pub struct TelegramFileId(pub String);

#[cfg(feature = "diesel")]
mod sql {
    use diesel::{
        backend::Backend,
        deserialize::{self, FromSql},
        serialize::{self, Output, ToSql},
        sql_types::{BigInt, Text},
        sqlite::Sqlite,
    };

    use super::{ChatId, TelegramFileId, UserId};

    impl ToSql<BigInt, Sqlite> for UserId {
        fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
            <i64 as ToSql<BigInt, Sqlite>>::to_sql(&self.0, out)
        }
    }

    impl FromSql<BigInt, Sqlite> for UserId {
        fn from_sql(bytes: <Sqlite as Backend>::RawValue<'_>) -> deserialize::Result<Self> {
            Ok(<i64 as FromSql<BigInt, Sqlite>>::from_sql(bytes)?.try_into()?)
        }
    }

    impl ToSql<BigInt, Sqlite> for ChatId {
        fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
            <i64 as ToSql<BigInt, Sqlite>>::to_sql(&self.0, out)
        }
    }

    impl FromSql<BigInt, Sqlite> for ChatId {
        fn from_sql(bytes: <Sqlite as Backend>::RawValue<'_>) -> deserialize::Result<Self> {
            <i64 as FromSql<BigInt, Sqlite>>::from_sql(bytes).map(Self)
        }
    }

    impl ToSql<Text, Sqlite> for TelegramFileId {
        fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
            <String as ToSql<Text, Sqlite>>::to_sql(&self.0, out)
        }
    }

    impl FromSql<Text, Sqlite> for TelegramFileId {
        fn from_sql(bytes: <Sqlite as Backend>::RawValue<'_>) -> deserialize::Result<Self> {
            <String as FromSql<Text, Sqlite>>::from_sql(bytes).map(Self)
        }
    }
}
