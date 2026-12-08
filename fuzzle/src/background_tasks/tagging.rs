use chrono::{DateTime, Utc};
use itertools::Itertools;
use std::sync::PoisonError;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

use crate::{
    bot::InternalError,
    database::Database,
    tags::{EmojiTagLift, ScoredTagSuggestion},
    util::Emoji,
};

#[derive(Clone)]
pub struct LiftService {
    database: Database,
    last_computed: Arc<RwLock<DateTime<Utc>>>,
    lift: Arc<RwLock<Option<EmojiTagLift>>>,
    is_computing: Arc<AtomicBool>,
}

impl LiftService {
    #[tracing::instrument(skip(database))]
    pub fn new(database: Database, now: DateTime<Utc>) -> Self {
        let last_computed = Arc::new(RwLock::new(chrono::DateTime::<chrono::Utc>::MIN_UTC));
        let service = Self {
            database,
            last_computed,
            lift: Arc::new(RwLock::new(None)),
            is_computing: Arc::new(false.into()),
        };
        service.request_recompute(now);
        service
    }

    /// does not wait for completion
    pub fn request_recompute(&self, now: DateTime<Utc>) {
        let should_recompute =
            { now - *self.last_computed.read().unwrap_or_else(PoisonError::into_inner) > chrono::Duration::minutes(5) };
        if !should_recompute {
            return;
        }
        if self
            .is_computing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            == Ok(false)
        {
            let val = self.clone();
            tokio::spawn(async move {
                match val.database.get_all_tag_emoji_pairs().await {
                    Ok(pairs) => {
                        let span = tracing::info_span!("spawn_blocking_regenerate_lift").or_current();
                        let lift = env::blocking(move || span.in_scope(|| EmojiTagLift::generate(pairs)))
                            .await
                            .expect("lift generation to finish");
                        *val.lift.write().unwrap_or_else(PoisonError::into_inner) = Some(lift);
                        *val.last_computed.write().unwrap_or_else(PoisonError::into_inner) = now;
                    }
                    Err(err) => tracing::error!("async task error: {err:?}"),
                }
                val.is_computing.store(false, Ordering::Release);
            });
        }
    }

    pub fn suggest_tags_for_emojis(&self, emojis: Vec<Emoji>) -> Result<Vec<ScoredTagSuggestion>, InternalError> {
        let mut tags = Vec::new();
        for emoji in emojis.into_iter().unique() {
            tags.extend(self.suggest_tags_for_emoji(emoji)?);
        }
        Ok(tags)
    }

    pub fn suggest_emojis_for_tag(&self, tag: String) -> Result<Vec<ScoredTagSuggestion<Emoji>>, InternalError> {
        Ok(self
            .lift
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or_else(
                || {
                    tracing::warn!("lift is not computed yet");
                    vec![]
                },
                |lift| lift.emojis_for_tag(&tag),
            ))
    }

    pub fn suggest_tags_for_emoji(&self, emoji: Emoji) -> Result<Vec<ScoredTagSuggestion>, InternalError> {
        Ok(self
            .lift
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or_else(
                || {
                    tracing::warn!("lift is not computed yet");
                    vec![]
                },
                |lift| lift.tags_for_emoji(&emoji),
            ))
    }
}
