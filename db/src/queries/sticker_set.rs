use chrono::NaiveDateTime;
use diesel::{
    delete,
    dsl::count_star,
    insert_into,
    prelude::*,
    sql_types::{Bool, Integer, Text},
    upsert::excluded,
};
use itertools::Itertools;
use telegram::UserId;

use crate::{
    BanReason, Sticker, StickerChange, StickerFileId, StickerId, StickerSetId, schema_model::StickerSet, sql, sql_query,
};

use super::DatabaseError;

use super::Database;

use super::super::schema::*;

define_sql_function! {
    /// Represents the `max` aggregate function for text, which doesn't make any sense, but diesel would complain otherwise
    #[aggregate]
    fn max(expr: diesel::sql_types::Text) -> diesel::sql_types::Text;
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn upsert_sticker_set_with_title(
        &self,
        set_id: &StickerSetId,
        title: &str,
        added_by_user_id: Option<UserId>, // only set if the set is new, not updated
    ) -> Result<(), DatabaseError> {
        let set_id = set_id.clone();
        let title = title.to_string();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                Self::check_removed(&set_id, conn)?;
                insert_into(sticker_set::table)
                    .values((
                        sticker_set::id.eq(set_id),
                        sticker_set::title.eq(title),
                        sticker_set::added_by_user_id.eq(added_by_user_id),
                    ))
                    .on_conflict(sticker_set::id)
                    .do_update()
                    .set((sticker_set::title.eq(excluded(sticker_set::title)),))
                    .execute(conn)?;
                Ok(())
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn upsert_sticker_set_with_creator(
        &self,
        set_id: &StickerSetId,
        created_by_user_id: UserId,
        added_by_user_id: Option<UserId>,
    ) -> Result<(), DatabaseError> {
        let set_id = set_id.clone();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                Self::check_removed(&set_id, conn)?;
                insert_into(sticker_set::table)
                    .values((
                        sticker_set::id.eq(set_id),
                        sticker_set::created_by_user_id.eq(created_by_user_id),
                        sticker_set::added_by_user_id.eq(added_by_user_id),
                    ))
                    .on_conflict(sticker_set::id)
                    .do_update()
                    .set((sticker_set::created_by_user_id.eq(created_by_user_id),))
                    .execute(conn)?;
                Ok(())
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_telegram_pack_id(
        &self,
        set_id: &StickerSetId,
        telegram_pack_id: i64,
    ) -> Result<(), DatabaseError> {
        let set_id = set_id.clone();
        self.exec_write(move |conn| {
            diesel::update(sticker_set::table.find(set_id))
                .set(sticker_set::telegram_pack_id.eq(telegram_pack_id))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// title and creator is sometimes not known immediately
    /// does not update last_fetched
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn upsert_sticker_set(
        &self,
        set_id: &StickerSetId,
        added_by_user_id: Option<UserId>,
    ) -> Result<(), DatabaseError> {
        let set_id = set_id.clone();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                Self::check_removed(&set_id, conn)?;
                insert_into(sticker_set::table)
                    .values((sticker_set::id.eq(set_id), sticker_set::added_by_user_id.eq(added_by_user_id)))
                    .on_conflict(sticker_set::id)
                    .do_nothing()
                    .execute(conn)?;
                Ok(())
            })
        })
        .await
    }

    fn check_removed(set_id: &StickerSetId, conn: &mut SqliteConnection) -> Result<(), DatabaseError> {
        let removed: Option<String> = removed_set::table
            .filter(removed_set::id.eq(set_id))
            .select(removed_set::id)
            .first(conn)
            .optional()?;
        if removed.is_some() {
            Err(DatabaseError::TryingToInsertRemovedSet)
        } else {
            Ok(())
        }
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn is_sticker_set_banned(&self, sticker_set_id: &StickerSetId) -> Result<bool, DatabaseError> {
        let sticker_set_id = sticker_set_id.to_string();
        self.exec(move |conn| {
            let res: i64 = removed_set::table
                .filter(removed_set::id.eq(sticker_set_id))
                .select(count_star())
                .get_result(conn)?;
            Ok(res != 0)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_set_by_sticker_id(
        &self,
        sticker_id: &StickerId,
    ) -> Result<Option<StickerSet>, DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec(move |conn| {
            Ok(sticker_set::table
                .filter(
                    sticker_set::id.eq_any(
                        sticker::table
                            .filter(sticker::id.eq(sticker_id))
                            .select(sticker::sticker_set_id),
                    ),
                )
                .select(StickerSet::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn unban_set(&self, set_id: &StickerSetId) -> Result<Option<UserId>, DatabaseError> {
        let set_id = set_id.to_string();
        self.exec_write(move |conn| {
            let original_adder: Option<UserId> = delete(removed_set::table.filter(removed_set::id.eq(set_id)))
                .returning(removed_set::added_by_user_id)
                .get_result(conn)?;
            Ok(original_adder)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_set(
        &self,
        set_id: &StickerSetId,
        added_by_user_id: Option<UserId>,
        reason: BanReason,
        at: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        let set_id = set_id.to_string();
        self.exec_write(move |conn| {
            insert_into(removed_set::table)
                .values((
                    removed_set::id.eq(set_id),
                    removed_set::added_by_user_id.eq(added_by_user_id),
                    removed_set::reason.eq(reason),
                    removed_set::removed_at.eq(at),
                ))
                .on_conflict_do_nothing()
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn delete_sticker_set(&self, set_id: &StickerSetId) -> Result<(), DatabaseError> {
        let set_id = set_id.to_string();
        self.exec_write(move |conn| {
            delete(sticker_set::table.filter(sticker_set::id.eq(set_id))).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_latest_stickers(
        &self,
        limit: i64,
        before: NaiveDateTime,
        hidden_tags: Vec<String>,
    ) -> Result<Vec<Sticker>, DatabaseError> {
        self.exec(move |conn| {
            let hidden_tags = super::sticker_tagging::with_implying_tags(conn, hidden_tags)?;
            Ok(sticker::table
                .select(Sticker::as_select())
                .filter(sticker::created_at.lt(before))
                .filter(diesel::dsl::not(diesel::dsl::exists(
                    sticker_file_tag::table
                        .filter(sticker_file_tag::sticker_file_id.eq(sticker::sticker_file_id))
                        .filter(sticker_file_tag::tag.eq_any(hidden_tags)),
                )))
                .order_by(sticker::created_at.desc())
                .limit(limit)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_latest_sticker_sets(
        &self,
        limit: i64,
        before: NaiveDateTime,
    ) -> Result<Vec<StickerSet>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_set::table
                .select(StickerSet::as_select())
                .filter(diesel::dsl::exists(sticker::table.filter(sticker::sticker_set_id.eq(sticker_set::id))))
                .filter(sticker_set::created_at.lt(before))
                .order_by(sticker_set::created_at.desc())
                .limit(limit)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_n_latest_sticker_changes(&self, n: i64) -> Result<Vec<StickerChange>, DatabaseError> {
        self
            .exec(move |conn| {
        Ok(sql_query("select sticker.id AS sticker_id, sticker_set_id, count(case when julianday('now') - julianday(sticker_file.created_at) < 1 then true else null end) as today, count(case when julianday('now') - julianday(sticker_file.created_at) < 7 then true else null end) as this_week from sticker inner join sticker_file on sticker.sticker_file_id = sticker_file.id where julianday('now') - julianday(sticker_file.created_at) < 7 group by sticker_set_id order by max(sticker_file.created_at) desc limit 10;")
            .load(conn)?)
            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_owned_sticker_sets_by_bot(
        &self,
        bot_username: &str,
        user_id: UserId,
    ) -> Result<Vec<StickerSet>, DatabaseError> {
        let bot_username = bot_username.to_string();
        self.exec(move |conn| {
            Ok(sticker_set::table
                .filter(sticker_set::created_by_user_id.eq(user_id))
                .filter(sticker_set::id.like(format!("%_by_{bot_username}")))
                .select(StickerSet::as_select())
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_owned_sticker_sets(
        &self,
        user_id: UserId,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<StickerSet>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_set::table
                .filter(sticker_set::created_by_user_id.eq(user_id))
                .select(StickerSet::as_select())
                .order_by(sticker_set::created_at.desc())
                .limit(limit)
                .offset(offset)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_sets_by_ids(&self, ids: Vec<StickerSetId>) -> Result<Vec<StickerSet>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_set::table
                .select(StickerSet::as_select())
                .filter(sticker_set::id.eq_any(ids.iter().map(ToString::to_string)))
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_sets(&self, limit: i64, offset: i64) -> Result<Vec<StickerSet>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_set::table
                .select(StickerSet::as_select())
                .order_by(sticker_set::id)
                .limit(limit)
                .offset(offset)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn search_sticker_sets(
        &self,
        text: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<StickerSet>, DatabaseError> {
        let text = text.trim().to_owned();
        self.exec(move |conn| {
            let (long, short): (Vec<&str>, Vec<&str>) = text.split_whitespace().partition(|w| w.chars().count() >= 3);
            let mut query = sticker_set::table.select(StickerSet::as_select()).into_boxed();
            if !long.is_empty() {
                let phrases = long
                    .iter()
                    .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
                    .join(" AND ");
                query = query.filter(
                    sticker_set::id.eq_any(
                        sticker_set_fts::table
                            .select(sticker_set_fts::id)
                            .filter(sql::<Bool>("sticker_set_fts MATCH ").bind::<Text, _>(phrases)),
                    ),
                );
            }
            for word in short {
                let pattern = format!("%{}%", escape_like(word));
                query = query.filter(
                    sticker_set::id
                        .like(pattern.clone())
                        .escape('\\')
                        .or(sticker_set::title.like(pattern).escape('\\')),
                );
            }
            Ok(query
                .order_by(sticker_set::id.like(escape_like(&text)).escape('\\').desc())
                .then_order_by(sql::<Integer>("length(coalesce(sticker_set.title, sticker_set.id))"))
                .then_order_by(sticker_set::id)
                .limit(limit)
                .offset(offset)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_owned_sticker_set_count(&self, user_id: UserId) -> Result<i64, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_set::table
                .filter(sticker_set::created_by_user_id.eq(user_id))
                .select(count_star())
                .first(conn)?)
        })
        .await
    }

    /// returns id of sticker in the set
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn sticker_set_contains_file(
        &self,
        set_id: &StickerSetId,
        file_id: &StickerFileId,
    ) -> Result<Option<String>, DatabaseError> {
        let set_id = set_id.to_string();
        let file_id = file_id.to_string();
        self.exec(move |conn| {
            Ok(sticker::table
                .filter(sticker::sticker_set_id.eq(set_id))
                .filter(sticker::sticker_file_id.eq(file_id))
                .select(sticker::id)
                .first(conn)
                .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    /// only returns the known set ids
    pub async fn get_set_ids_by_set_ids(&self, set_ids: &[StickerSetId]) -> Result<Vec<StickerSetId>, DatabaseError> {
        let set_ids = set_ids.to_vec();
        self.exec(move |conn| {
            Ok(sticker_set::table
                .filter(sticker_set::id.eq_any(set_ids))
                .select(sticker_set::id)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn removed_set_reason(&self, set_id: &StickerSetId) -> Result<Option<BanReason>, DatabaseError> {
        let set_id = set_id.to_string();
        self.exec(move |conn| {
            Ok(removed_set::table
                .find(set_id)
                .select(removed_set::reason)
                .first(conn)
                .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_banned_sticker_count_for_set_id(&self, set_id: &StickerSetId) -> Result<i64, DatabaseError> {
        let set_id = set_id.to_string();
        self.exec(move |conn| {
            Ok(banned_sticker::table
                .filter(banned_sticker::sticker_set_id.eq(set_id))
                .count()
                .get_result(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_discovery_offset(&self) -> Result<usize, DatabaseError> {
        self.exec(|conn| {
            let offset: i64 = bot_state::table.select(bot_state::discovery_offset).first(conn)?;
            Ok(usize::try_from(offset)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_discovery_offset(&self, offset: usize) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            diesel::update(bot_state::table)
                .set(bot_state::discovery_offset.eq(i64::try_from(offset)?))
                .execute(conn)?;
            Ok(())
        })
        .await
    }
}

fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}
