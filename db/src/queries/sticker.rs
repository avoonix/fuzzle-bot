use diesel::{
    delete,
    dsl::{count_star, exists, not},
    insert_into,
    prelude::*,
    sql_types::{BigInt, Bool, Nullable, Text},
    update,
};
use itertools::Itertools;
use std::collections::HashSet;
use telegram::{TelegramFileId, UserId};

use crate::{
    BanReason, BannedSticker, Emoji, Sticker, StickerFile, StickerFileId, StickerId, StickerIdStickerFileId,
    StickerSet, StickerSetId, StickerType, min_max, sql, sql_query,
};

use super::DatabaseError;
use super::sticker_tagging::{expanded_tags, tag_counts, tag_counts_query, tag_names, with_implying_tags};

use super::Database;

use super::super::schema::*;

define_sql_function! {
    /// Represents the `max` aggregate function for text, which doesn't make any sense, but diesel would complain otherwise
    #[aggregate]
    fn max(expr: diesel::sql_types::Text) -> diesel::sql_types::Text;
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_set_by_id(
        &self,
        sticker_set_id: &StickerSetId,
    ) -> Result<Option<StickerSet>, DatabaseError> {
        let sticker_set_id = sticker_set_id.to_string();
        self.exec(move |conn| {
            let set = sticker_set::table
                .filter(sticker_set::id.eq(sticker_set_id))
                .select(StickerSet::as_select())
                .first(conn)
                .optional()?;
            Ok(set)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn update_sticker(
        &self,
        sticker_id: StickerId,
        file_id: TelegramFileId,
        emoji: Option<Emoji>,
    ) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            update(sticker::table)
                .filter(sticker::id.eq(sticker_id))
                .set((
                    sticker::telegram_file_identifier.eq(file_id),
                    sticker::emoji.eq(emoji.map(|e| e.to_string_without_variant())),
                ))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn create_file(
        &self,
        sticker_file_id: &StickerFileId,
        thumbnail_file_id: Option<TelegramFileId>,
        sticker_type: StickerType,
    ) -> Result<(), DatabaseError> {
        let sticker_file_id = sticker_file_id.clone();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                Self::check_removed_sticker(&sticker_file_id, conn)?;
                let q = insert_into(sticker_file::table)
                    .values((
                        sticker_file::id.eq(sticker_file_id),
                        sticker_file::thumbnail_file_id.eq(thumbnail_file_id.clone()),
                        sticker_file::sticker_type.eq(sticker_type),
                    ))
                    .on_conflict(sticker_file::id);
                if let Some(thumbnail_file_id) = thumbnail_file_id {
                    q.do_update()
                        .set(sticker_file::thumbnail_file_id.eq(thumbnail_file_id))
                        .execute(conn)?;
                } else {
                    q.do_nothing().execute(conn)?;
                }
                Ok(())
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn find_canonical_sticker_file_id(
        &self,
        sticker_file_id: &StickerFileId,
    ) -> Result<StickerFileId, DatabaseError> {
        let sticker_file_id = sticker_file_id.clone();
        self.exec(move |conn| {
            let mut sticker_file_id = sticker_file_id;
            let mut iterations = 0;
            loop {
                let merged_sticker_file_id = merged_sticker::table
                    .select(merged_sticker::canonical_sticker_file_id)
                    .filter(merged_sticker::removed_sticker_file_id.eq(&sticker_file_id))
                    .first(conn)
                    .optional()?;
                iterations += 1;
                if iterations > 100 {
                    tracing::error!("potential infinite loop for file {sticker_file_id}");
                    break;
                }
                if let Some(merged_sticker_file_id) = merged_sticker_file_id {
                    sticker_file_id = merged_sticker_file_id;
                } else {
                    break;
                }
            }
            Ok(sticker_file_id)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn create_sticker(
        &self,
        sticker_id: &StickerId,
        file_id: &TelegramFileId,
        emoji: Option<Emoji>,
        set_id: &StickerSetId,
        sticker_file_id: &StickerFileId,
    ) -> Result<(), DatabaseError> {
        let sticker_id = sticker_id.to_string();
        let file_id = file_id.clone();
        let set_id = set_id.to_string();
        let sticker_file_id = sticker_file_id.clone();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                Self::check_removed_sticker(&sticker_file_id, conn)?;
                if diesel::select(diesel::dsl::exists(banned_sticker::table.find(&sticker_id))).get_result(conn)? {
                    return Err(DatabaseError::TryingToInsertRemovedSticker);
                }
                insert_into(sticker::table)
                    .values((
                        sticker::id.eq(sticker_id),
                        sticker::sticker_set_id.eq(set_id),
                        sticker::telegram_file_identifier.eq(file_id),
                        sticker::sticker_file_id.eq(sticker_file_id.to_string()),
                        sticker::emoji.eq(emoji.map(|e| e.to_string_without_variant())),
                    ))
                    .on_conflict_do_nothing()
                    .execute(conn)?;

                Ok(())
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn files_tagged_with_any(
        &self,
        files: Vec<StickerFileId>,
        tags: Vec<String>,
    ) -> Result<HashSet<StickerFileId>, DatabaseError> {
        self.exec(move |conn| {
            let tags = with_implying_tags(conn, tags)?;
            Ok(sticker_file_tag::table
                .filter(sticker_file_tag::sticker_file_id.eq_any(files.iter().map(ToString::to_string)))
                .filter(sticker_file_tag::tag.eq_any(tags))
                .select(sticker_file_tag::sticker_file_id)
                .distinct()
                .load::<StickerFileId>(conn)?
                .into_iter()
                .collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_stickers_in_set(&self, set_id: &StickerSetId) -> Result<Vec<Sticker>, DatabaseError> {
        let set_id = set_id.to_string();
        self.exec(move |conn| {
            Ok(sticker::table
                .filter(sticker::sticker_set_id.eq(set_id))
                .select(Sticker::as_select())
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_by_id(&self, sticker_id: &StickerId) -> Result<Option<Sticker>, DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec(move |conn| {
            Ok(sticker::table
                .filter(sticker::id.eq(sticker_id))
                .select(Sticker::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_some_sticker_by_file_id(
        &self,
        sticker_file_id: &StickerFileId,
    ) -> Result<Option<Sticker>, DatabaseError> {
        let sticker_file_id = sticker_file_id.to_string();
        self.exec(move |conn| {
            Ok(sticker::table
                .filter(sticker::sticker_file_id.eq(sticker_file_id))
                .select(Sticker::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_tags_by_file_id(
        &self,
        sticker_file_id: &StickerFileId,
    ) -> Result<Vec<String>, DatabaseError> {
        let sticker_file_id = sticker_file_id.to_string();
        self.exec(move |conn| {
            tag_names(
                conn,
                concat!("SELECT tag FROM (", expanded_tags!("WHERE s.sticker_file_id = ?1"), ")"),
                sticker_file_id,
            )
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_multiple_sticker_tags(
        &self,
        sticker_ids: Vec<StickerId>,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        let sticker_ids = serde_json::to_string(&sticker_ids.iter().map(ToString::to_string).collect_vec())?;
        self.exec(move |conn| {
            tag_counts(
                conn,
                tag_counts_query!("SELECT sticker_file_id FROM sticker WHERE id IN (SELECT value FROM json_each(?1))"),
                sticker_ids,
            )
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_random_sticker_to_tag(&self) -> Result<Option<Sticker>, DatabaseError> {
        self.exec(move |conn| {
            let start: Option<i64> = sticker::table
                .select(sql::<Nullable<BigInt>>("abs(random()) % (max(rowid) + 1)"))
                .first(conn)?;
            let mut first_from = |from: i64| {
                sticker::table
                    .filter(not(exists(
                        sticker_file_tag::table.filter(sticker_file_tag::sticker_file_id.eq(sticker::sticker_file_id)),
                    )))
                    .filter(sql::<Bool>("sticker.rowid >= ").bind::<BigInt, _>(from))
                    .order(sql::<BigInt>("sticker.rowid"))
                    .select(Sticker::as_select())
                    .first(conn)
                    .optional()
            };
            let Some(start) = start else {
                return Ok(None);
            };
            Ok(match first_from(start)? {
                Some(sticker) => Some(sticker),
                None => first_from(0)?,
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_files_by_ids(
        &self,
        sticker_file_ids: &[StickerFileId],
    ) -> Result<Vec<StickerFile>, DatabaseError> {
        let sticker_file_ids = sticker_file_ids.to_vec();
        self.exec(move |conn| {
            Ok(sticker_file::table
                .filter(sticker_file::id.eq_any(sticker_file_ids))
                .select(StickerFile::as_select())
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_file_by_sticker_id(
        &self,
        sticker_id: &StickerId,
    ) -> Result<Option<StickerFile>, DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec(move |conn| {
            Ok(sticker_file::table
                .filter(
                    sticker_file::id.eq_any(
                        sticker::table
                            .filter(sticker::id.eq(sticker_id))
                            .select(sticker::sticker_file_id),
                    ),
                )
                .select(StickerFile::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_some_sticker_ids_for_sticker_file_ids(
        &self,
        sticker_file_ids: Vec<StickerFileId>,
    ) -> Result<Vec<StickerIdStickerFileId>, DatabaseError> {
        self.exec(move |conn| {
            let result: Vec<(StickerFileId, StickerId)> = sticker::table
                .group_by(sticker::sticker_file_id)
                .select((sticker::sticker_file_id, max(sticker::id)))
                .filter(sticker::sticker_file_id.eq_any(sticker_file_ids))
                .load(conn)?;
            Ok(result
                .into_iter()
                .map(|(sticker_file_id, sticker_id)| StickerIdStickerFileId { sticker_file_id, sticker_id })
                .collect_vec())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_file_ids_by_sticker_id(
        &self,
        sticker_ids: &[StickerId],
    ) -> Result<Vec<StickerFileId>, DatabaseError> {
        let sticker_ids = sticker_ids.to_vec();
        self.exec(move |conn| {
            let result: Vec<StickerFileId> = sticker::table
                .select(sticker::sticker_file_id)
                .distinct()
                .filter(sticker::id.eq_any(sticker_ids))
                .load(conn)?;
            Ok(result)
        })
        .await
    }

    /// including itself (so there's always at least one entry in the list)
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_overlapping_sets(&self, set_id: &StickerSetId) -> Result<Vec<(StickerSetId, i64)>, DatabaseError> {
        let set_id = set_id.to_string();
        self.exec(move |conn| {
            let (sticker1, sticker2) = diesel::alias!(sticker as sticker1, sticker as sticker2);
            Ok(sticker1
                .group_by(sticker1.field(sticker::sticker_set_id))
                .filter(
                    sticker1.field(sticker::sticker_file_id).eq_any(
                        sticker2
                            .filter(sticker2.field(sticker::sticker_set_id).eq(&set_id))
                            .select(sticker2.field(sticker::sticker_file_id)),
                    ),
                )
                .select((sticker1.field(sticker::sticker_set_id), count_star()))
                .order_by(count_star().desc())
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sets_containing_file(
        &self,
        sticker_file_id: &StickerFileId,
    ) -> Result<Vec<StickerSet>, DatabaseError> {
        let sticker_file_id = sticker_file_id.to_string();
        self.exec(move |conn| {
            Ok(sticker_set::table
                .filter(
                    sticker_set::id.eq_any(
                        sticker::table
                            .filter(sticker::sticker_file_id.eq(sticker_file_id))
                            .select(sticker::sticker_set_id),
                    ),
                )
                .select(StickerSet::as_select())
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn update_file_lock(
        &self,
        file_id: &StickerFileId,
        user_id: UserId,
        locked: bool,
    ) -> Result<(), DatabaseError> {
        let file_id = file_id.to_string();
        self.exec_write(move |conn| {
            let user_id = locked.then_some(user_id);
            let updated_rows = diesel::update(sticker_file::table)
                .filter(sticker_file::id.eq(file_id))
                .set(sticker_file::tags_locked_by_user_id.eq(user_id))
                .execute(conn)?;
            debug_assert_eq!(updated_rows, 1);
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_sticker_emojis(&self, sticker_id: &StickerId) -> Result<Vec<Emoji>, DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec(move |conn| {
            let (sticker1, sticker2) = diesel::alias!(sticker as sticker1, sticker as sticker2);
            let emojis: Vec<Option<String>> = sticker1
                .filter(
                    sticker1.field(sticker::sticker_file_id).eq_any(
                        sticker2
                            .filter(sticker2.field(sticker::id).eq(sticker_id))
                            .select(sticker2.field(sticker::sticker_file_id)),
                    ),
                )
                .select(sticker1.field(sticker::emoji))
                .load(conn)?;

            Ok(emojis
                .into_iter()
                .filter_map(|e| e.map(|e| Emoji::new_from_string_single(&e)))
                .collect_vec())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn delete_sticker(&self, sticker_id: &StickerId) -> Result<(), DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec_write(move |conn| {
            delete(sticker::table.filter(sticker::id.eq(sticker_id))).execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn clean_up_sticker_files_without_stickers_and_without_tags(
        &self,
        current_time: chrono::NaiveDateTime,
    ) -> Result<Vec<StickerFileId>, DatabaseError> {
        self.exec_write(move |conn| {
            Ok(delete(
                sticker_file::table
                    .filter(sticker_file::id.ne_all(sticker::table.select(sticker::sticker_file_id)))
                    .filter(sticker_file::id.ne_all(sticker_file_tag::table.select(sticker_file_tag::sticker_file_id)))
                    .filter(sticker_file::id.ne_all(banned_sticker::table.select(banned_sticker::sticker_file_id)))
                    .filter(sticker_file::created_at.lt(current_time - chrono::Duration::hours(24))),
            )
            .returning(sticker_file::id)
            .load(conn)?)
        })
        .await
    }

    // select * from sticker_file where id not in (select sticker_file_id from sticker) and id not in (select sticker_file_id from sticker_file_tag) and created_at < '2024-10-22 05:47:51';

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn is_favorite(&self, sticker_id: &StickerId, user_id: UserId) -> Result<bool, DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec(move |conn| {
            Ok(sticker_user::table
                .filter(sticker_user::user_id.eq(user_id))
                .filter(sticker_user::sticker_id.eq(sticker_id))
                .select(sticker_user::is_favorite)
                .first(conn)
                .optional()?
                .unwrap_or_default())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_recently_used_stickers(
        &self,
        user_id: UserId,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Sticker>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker::table
                .inner_join(sticker_user::table)
                .filter(sticker_user::user_id.eq(user_id))
                .select(Sticker::as_select())
                .order_by((sticker_user::is_favorite.desc(), sticker_user::last_used.desc()))
                .limit(limit)
                .offset(offset)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn add_or_modify_potential_merge(
        &self,
        file_id_a: &str,
        file_id_b: &str,
        method: &str,
    ) -> Result<(), DatabaseError> {
        let file_id_a = file_id_a.to_string();
        let file_id_b = file_id_b.to_string();
        let method = method.to_string();
        self.exec_write(move |conn| {
            let (smaller, bigger) = min_max(file_id_a, file_id_b);
            insert_into(potentially_similar_file::table)
                .values((
                    potentially_similar_file::file_id_a.eq(smaller),
                    potentially_similar_file::file_id_b.eq(bigger),
                    potentially_similar_file::method.eq(&method),
                ))
                .on_conflict((potentially_similar_file::file_id_a, potentially_similar_file::file_id_b))
                .do_update()
                .set(potentially_similar_file::method.eq(&method))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_merge_candidate_file_ids(
        &self,
        file_id: &StickerFileId,
        method: &str,
    ) -> Result<Vec<StickerFileId>, DatabaseError> {
        let file_id = file_id.to_string();
        let method = method.to_string();
        self.exec(move |conn| {
            Ok(potentially_similar_file::table
                .select(potentially_similar_file::file_id_a)
                .distinct()
                .filter(
                    potentially_similar_file::file_id_b
                        .eq(&file_id)
                        .and(potentially_similar_file::method.eq(&method)),
                )
                .union(
                    potentially_similar_file::table
                        .select(potentially_similar_file::file_id_b)
                        .distinct()
                        .filter(
                            potentially_similar_file::file_id_a
                                .eq(&file_id)
                                .and(potentially_similar_file::method.eq(&method)),
                        ),
                )
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn merge_stickers(
        &self,
        canonical_file_id: &str,
        duplicate_file_id: &str,
        user_id: Option<UserId>,
    ) -> Result<(), DatabaseError> {
        let canonical_file_id = canonical_file_id.to_string();
        let duplicate_file_id = duplicate_file_id.to_string();
        let rule = self.rule.clone();
        self
            .exec_write(move |conn| { Ok(
                    conn.immediate_transaction(|conn| {
            let stickers_affected_merge = sql_query("INSERT INTO merged_sticker (canonical_sticker_file_id, removed_sticker_file_id, removed_sticker_id, removed_sticker_set_id, created_by_user_id)
               SELECT ?1, sticker_file_id, id, sticker_set_id, ?2 FROM sticker WHERE sticker_file_id = ?3")
                                .bind::<Text, _>(&canonical_file_id)
                                .bind::<Nullable<BigInt>, _>(user_id)
                                .bind::<Text, _>(&duplicate_file_id)
                                .execute(conn)?;

            sql_query("INSERT OR IGNORE INTO sticker_file_tag_vote (sticker_file_id, tag, user_id, vote, created_at)
                       SELECT ?1, tag, user_id, vote, created_at FROM sticker_file_tag_vote WHERE sticker_file_id = ?2 AND NOT is_model")
                                .bind::<Text, _>(&canonical_file_id)
                                .bind::<Text, _>(&duplicate_file_id)
                                .execute(conn)?;
            super::sticker_tagging::refresh_public_tags(conn, std::slice::from_ref(&canonical_file_id), &rule)?;

            let stickers_affected_update = update(sticker::table)
                .filter(sticker::sticker_file_id.eq(&duplicate_file_id))
                .set(sticker::sticker_file_id.eq(&canonical_file_id))
                                .execute(conn)?;

            delete(
                sticker_file_tag::table.filter(sticker_file_tag::sticker_file_id.eq(&duplicate_file_id))
            ).execute(conn)?;

            delete(
                sticker_file::table.filter(sticker_file::id.eq(&duplicate_file_id))
            ).execute(conn)?;

            debug_assert_eq!(stickers_affected_merge, stickers_affected_update);

            QueryResult::Ok(())
        })?)

            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_most_duplicated_stickers(&self, limit: i64, offset: i64) -> Result<Vec<Sticker>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sql_query(
                "SELECT * FROM sticker GROUP BY sticker.sticker_file_id ORDER BY count(*) DESC LIMIT ?1 OFFSET ?2",
            )
            .bind::<BigInt, _>(limit)
            .bind::<BigInt, _>(offset)
            .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_most_used_emojis(&self, limit: i64, offset: i64) -> Result<Vec<(Emoji, i64)>, DatabaseError> {
        self.exec(move |conn| {
            let result: Vec<(Option<String>, i64)> = sticker::table
                .group_by(sticker::emoji)
                .select((sticker::emoji, count_star()))
                .order_by(count_star().desc())
                .limit(limit)
                .offset(offset)
                .load(conn)?;

            Ok(result
                .into_iter()
                .filter_map(|res| res.0.map(|emoji| (Emoji::new_from_string_single(emoji), res.1)))
                .collect_vec())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn allow_file(
        &self,
        file_id: &StickerFileId,
        by: Option<UserId>,
        at: chrono::NaiveDateTime,
        hide: bool,
    ) -> Result<Vec<StickerSetId>, DatabaseError> {
        let file_id = file_id.to_string();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                let sets: Vec<StickerSetId> =
                    delete(banned_sticker::table.filter(banned_sticker::sticker_file_id.eq(&file_id)))
                        .returning(banned_sticker::sticker_set_id)
                        .get_results(conn)?;
                let (allowed, hidden) = if hide { (None, Some(at)) } else { (Some(at), None) };
                update(sticker_file::table.find(&file_id))
                    .set((
                        sticker_file::allowed_by_user_id.eq(by.filter(|_| !hide)),
                        sticker_file::allowed_at.eq(allowed),
                        sticker_file::hide_marked_by_user_id.eq(by.filter(|_| hide)),
                        sticker_file::hide_marked_at.eq(hidden),
                        sticker_file::hidden.eq(hide),
                    ))
                    .execute(conn)?;
                QueryResult::Ok(sets.into_iter().unique().collect())
            })
            .map_err(DatabaseError::from)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn is_file_protected(&self, file_id: &StickerFileId) -> Result<bool, DatabaseError> {
        let file_id = file_id.to_string();
        let marked = sticker_file::allowed_at
            .is_not_null()
            .or(sticker_file::hide_marked_at.is_not_null());
        self.exec(move |conn| {
            Ok(diesel::select(diesel::dsl::exists(sticker_file::table.find(file_id).filter(marked)))
                .get_result(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_file(
        &self,
        file_id: &StickerFileId,
        ban_reason: BanReason,
        at: chrono::NaiveDateTime,
    ) -> Result<Vec<(StickerId, StickerSetId)>, DatabaseError> {
        let file_id = file_id.to_string();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                let stickers: Vec<(
                    StickerId,
                    StickerSetId,
                    TelegramFileId,
                    Option<TelegramFileId>,
                    StickerType,
                    bool,
                )> = sticker::table
                    .inner_join(sticker_file::table)
                    .filter(sticker::sticker_file_id.eq(&file_id))
                    .select((
                        sticker::id,
                        sticker::sticker_set_id,
                        sticker::telegram_file_identifier,
                        sticker_file::thumbnail_file_id,
                        sticker_file::sticker_type,
                        sticker_file::file_unavailable,
                    ))
                    .load(conn)?;
                let rows = stickers
                    .iter()
                    .map(|(id, set, telegram_file, thumbnail, sticker_type, unavailable)| {
                        (
                            banned_sticker::id.eq(id),
                            banned_sticker::telegram_file_identifier.eq(telegram_file),
                            banned_sticker::sticker_set_id.eq(set),
                            banned_sticker::sticker_file_id.eq(&file_id),
                            banned_sticker::thumbnail_file_id.eq(thumbnail),
                            banned_sticker::sticker_type.eq(sticker_type),
                            banned_sticker::ban_reason.eq(ban_reason),
                            banned_sticker::file_unavailable.eq(unavailable),
                            banned_sticker::created_at.eq(at),
                        )
                    })
                    .collect_vec();
                diesel::insert_or_ignore_into(banned_sticker::table)
                    .values(rows)
                    .execute(conn)?;
                delete(sticker::table.filter(sticker::sticker_file_id.eq(&file_id))).execute(conn)?;
                if matches!(ban_reason, BanReason::Manual | BanReason::Confirmed) {
                    update(sticker_file::table.find(&file_id))
                        .set((
                            sticker_file::allowed_by_user_id.eq(None::<UserId>),
                            sticker_file::allowed_at.eq(None::<chrono::NaiveDateTime>),
                            sticker_file::hide_marked_by_user_id.eq(None::<UserId>),
                            sticker_file::hide_marked_at.eq(None::<chrono::NaiveDateTime>),
                        ))
                        .execute(conn)?;
                }
                QueryResult::Ok(stickers.into_iter().map(|(id, set, ..)| (id, set)).collect())
            })
            .map_err(DatabaseError::from)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn add_banned_sticker(&self, banned: BannedSticker) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            diesel::insert_or_ignore_into(banned_sticker::table)
                .values(banned)
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    fn check_removed_sticker(
        sticker_file_id: &StickerFileId,
        conn: &mut SqliteConnection,
    ) -> Result<(), DatabaseError> {
        let removed: Option<String> = banned_sticker::table
            .filter(banned_sticker::sticker_file_id.eq(sticker_file_id))
            .select(banned_sticker::id)
            .first(conn)
            .optional()?;
        if removed.is_some() {
            Err(DatabaseError::TryingToInsertRemovedSticker)
        } else {
            Ok(())
        }
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn is_sticker_banned(&self, sticker_id: &StickerId) -> Result<bool, DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec(move |conn| {
            let res: i64 = banned_sticker::table
                .filter(banned_sticker::id.eq(sticker_id))
                .select(count_star())
                .get_result(conn)?;
            Ok(res != 0)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_banned_sticker_by_sticker_file_id(
        &self,
        sticker_file_id: &StickerFileId,
    ) -> Result<Option<BannedSticker>, DatabaseError> {
        let sticker_file_id = sticker_file_id.to_string();
        self.exec(move |conn| {
            Ok(banned_sticker::table
                .filter(banned_sticker::sticker_file_id.eq(sticker_file_id))
                .select(BannedSticker::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_banned_sticker_by_sticker_id(
        &self,
        sticker_id: &StickerId,
    ) -> Result<Option<BannedSticker>, DatabaseError> {
        let sticker_id = sticker_id.to_string();
        self.exec(move |conn| {
            Ok(banned_sticker::table
                .filter(banned_sticker::id.eq(sticker_id))
                .select(BannedSticker::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }
}
