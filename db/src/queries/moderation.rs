use std::collections::{BTreeMap, BTreeSet};

use crate::BanReason;
use crate::Label;
use crate::sql_query;
use chrono::NaiveDateTime;
use diesel::dsl::exists;
use diesel::prelude::*;

use super::super::schema::*;
use super::{Database, DatabaseError};

#[derive(Debug, Clone)]
pub struct ModerationLabel {
    pub file: String,
    pub label: Label,
    pub sets: BTreeSet<String>,
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn moderation_labels(&self) -> Result<Vec<ModerationLabel>, DatabaseError> {
        self.exec(|conn| {
            let mut labels: BTreeMap<String, ModerationLabel> = BTreeMap::new();
            let banned: Vec<(String, String)> = banned_sticker::table
                .filter(banned_sticker::ban_reason.eq_any([BanReason::Manual, BanReason::Confirmed]))
                .select((banned_sticker::sticker_file_id, banned_sticker::sticker_set_id))
                .load(conn)?;
            let marked: Vec<(String, Option<String>, bool)> = sticker_file::table
                .left_join(sticker::table)
                .filter(
                    sticker_file::allowed_at
                        .is_not_null()
                        .or(sticker_file::hide_marked_at.is_not_null()),
                )
                .select((
                    sticker_file::id,
                    sticker::sticker_set_id.nullable(),
                    sticker_file::hide_marked_at.is_not_null(),
                ))
                .load(conn)?;
            let banned = banned.into_iter().map(|(file, set)| (file, Some(set), Label::Bad));
            let marked = marked
                .into_iter()
                .map(|(file, set, hide)| (file, set, if hide { Label::Hide } else { Label::Good }));
            for (file, set, label) in banned.chain(marked) {
                let entry = labels.entry(file.clone()).or_insert_with(|| ModerationLabel {
                    file,
                    label,
                    sets: BTreeSet::new(),
                });
                entry.sets.extend(set);
            }
            Ok(labels.into_values().collect())
        })
        .await
    }

    #[tracing::instrument(skip(self, scores), err(Debug))]
    pub async fn set_moderation_scores(&self, scores: Vec<(String, f32, f32)>) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                for (file, score, hide) in &scores {
                    diesel::update(sticker_file::table.find(file))
                        .set((sticker_file::moderation_score.eq(score), sticker_file::hide_score.eq(hide)))
                        .execute(conn)?;
                }
                QueryResult::Ok(())
            })
            .map_err(DatabaseError::from)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn apply_hidden(&self, visible: Option<f32>, hide: Option<f32>) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                let scored = sticker_file::moderation_score
                    .ge(visible.unwrap_or(f32::INFINITY))
                    .or(sticker_file::hide_score.ge(hide.unwrap_or(f32::INFINITY)));
                let should = sticker_file::hide_marked_at
                    .is_not_null()
                    .nullable()
                    .or(sticker_file::allowed_at.is_null().nullable().and(scored));
                diesel::update(
                    sticker_file::table
                        .filter(sticker_file::hidden.eq(false))
                        .filter(should),
                )
                .set(sticker_file::hidden.eq(true))
                .execute(conn)?;
                diesel::update(
                    sticker_file::table
                        .filter(sticker_file::hidden.eq(true))
                        .filter(diesel::dsl::not(should.assume_not_null())),
                )
                .set(sticker_file::hidden.eq(false))
                .execute(conn)?;
                QueryResult::Ok(())
            })
            .map_err(DatabaseError::from)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_hidden(&self, file: String, hidden: bool) -> Result<(), DatabaseError> {
        self.exec_write(move |conn| {
            Ok(diesel::update(sticker_file::table.find(file).filter(sticker_file::hidden.ne(hidden)))
                .set(sticker_file::hidden.eq(hidden))
                .execute(conn)
                .map(|_| ())?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn classifier_bans_since(&self, since: NaiveDateTime) -> Result<i64, DatabaseError> {
        self.exec(move |conn| {
            Ok(banned_sticker::table
                .filter(
                    banned_sticker::ban_reason
                        .eq(BanReason::Classifier)
                        .and(banned_sticker::created_at.ge(since)),
                )
                .select(diesel::dsl::count(banned_sticker::sticker_file_id).aggregate_distinct())
                .get_result(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_candidates(&self, ban: f32) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_file::table
                .filter(
                    sticker_file::allowed_at
                        .is_null()
                        .and(sticker_file::hide_marked_at.is_null())
                        .and(sticker_file::moderation_score.ge(ban)),
                )
                .filter(exists(sticker::table.filter(sticker::sticker_file_id.eq(sticker_file::id))))
                .order_by(sticker_file::moderation_score.desc())
                .select(sticker_file::id)
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn live_file_sample(&self, size: i64) -> Result<Vec<String>, DatabaseError> {
        #[derive(QueryableByName)]
        struct Id {
            #[diesel(sql_type = diesel::sql_types::Text)]
            id: String,
        }
        self.exec(move |conn| {
            let count: i64 = sticker_file::table
                .filter(exists(sticker::table.filter(sticker::sticker_file_id.eq(sticker_file::id))))
                .count()
                .get_result(conn)?;
            let ids: Vec<Id> = crate::sql::sql_query(
                "SELECT id FROM sticker_file f WHERE f.rowid % ?1 = 0 AND EXISTS (SELECT 1 FROM sticker WHERE sticker_file_id = f.id)",
            )
            .bind::<diesel::sql_types::BigInt, _>((count / size).max(1))
            .load(conn)?;
            Ok(ids.into_iter().map(|row| row.id).collect())
        })
        .await
    }

    pub async fn moderation_band_counts(
        &self,
        ban: Option<f32>,
        visible: Option<f32>,
        hide: Option<f32>,
    ) -> Result<(i64, i64), DatabaseError> {
        self.exec(move |conn| {
            let live = || {
                sticker_file::table
                    .filter(
                        sticker_file::allowed_at
                            .is_null()
                            .and(sticker_file::hide_marked_at.is_null()),
                    )
                    .filter(exists(sticker::table.filter(sticker::sticker_file_id.eq(sticker_file::id))))
            };
            let (ban, visible, hide) =
                (ban.unwrap_or(f32::INFINITY), visible.unwrap_or(f32::INFINITY), hide.unwrap_or(f32::INFINITY));
            let sure = live()
                .filter(sticker_file::moderation_score.ge(ban))
                .count()
                .get_result(conn)?;
            let uncertain = live()
                .filter(
                    sticker_file::moderation_score
                        .ge(visible)
                        .or(sticker_file::hide_score.ge(hide)),
                )
                .filter(
                    sticker_file::moderation_score
                        .lt(ban)
                        .or(sticker_file::moderation_score.is_null()),
                )
                .count()
                .get_result(conn)?;
            Ok((sure, uncertain))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn live_sticker_count_for_set_id(&self, set_id: String) -> Result<i64, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker::table
                .filter(sticker::sticker_set_id.eq(set_id))
                .count()
                .get_result(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn sticker_count_for_set_id(&self, set_id: String) -> Result<Option<i64>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_set::table
                .find(set_id)
                .select(sticker_set::sticker_count)
                .first(conn)
                .optional()?
                .flatten())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn doubted_per_set(
        &self,
        visible: f32,
        set_id: Option<String>,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        self.exec(move |conn| {
            let mut query = sticker::table
                .inner_join(sticker_file::table)
                .filter(sticker_file::moderation_score.ge(visible))
                .filter(sticker_file::allowed_at.is_null())
                .filter(sticker_file::hide_marked_at.is_null())
                .group_by(sticker::sticker_set_id)
                .select((sticker::sticker_set_id, diesel::dsl::count_star()))
                .into_boxed();
            if let Some(set_id) = set_id {
                query = query.filter(sticker::sticker_set_id.eq(set_id));
            }
            Ok(query.load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn scored_and_allowed_for_set_id(&self, set_id: String) -> Result<(i64, bool), DatabaseError> {
        self.exec(move |conn| {
            let stickers = || {
                sticker::table
                    .inner_join(sticker_file::table)
                    .filter(sticker::sticker_set_id.eq(set_id.clone()))
            };
            let scored = stickers()
                .filter(sticker_file::moderation_score.is_not_null())
                .count()
                .get_result(conn)?;
            let allowed =
                diesel::select(exists(stickers().filter(sticker_file::allowed_at.is_not_null()))).get_result(conn)?;
            Ok((scored, allowed))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_verdicts(&self, visible: f32) -> Result<Vec<(String, f64)>, DatabaseError> {
        #[derive(QueryableByName)]
        struct Verdict {
            #[diesel(sql_type = diesel::sql_types::Text)]
            id: String,
            #[diesel(sql_type = diesel::sql_types::Double)]
            bad_share: f64,
        }
        self.exec(move |conn| {
            let verdicts: Vec<Verdict> = sql_query(
                "SELECT id, avg(bad) AS bad_share FROM (
                     SELECT s.sticker_set_id AS id, f.allowed_at IS NULL AND f.moderation_score >= ?1 AS bad
                     FROM sticker s JOIN sticker_file f ON f.id = s.sticker_file_id
                     WHERE f.hide_marked_at IS NULL AND (f.allowed_at IS NOT NULL OR f.moderation_score IS NOT NULL)
                     UNION ALL SELECT sticker_set_id, 1 FROM banned_sticker
                 ) WHERE id NOT IN (SELECT id FROM removed_set) GROUP BY id
                 UNION ALL SELECT id, 1.0 FROM removed_set",
            )
            .bind::<diesel::sql_types::Float, _>(visible)
            .load(conn)?;
            Ok(verdicts.into_iter().map(|v| (v.id, v.bad_share)).collect())
        })
        .await
    }
}
