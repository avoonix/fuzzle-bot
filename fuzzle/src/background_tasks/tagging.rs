use chrono::{DateTime, Utc};
use itertools::Itertools;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tracing::warn;

use tokio::sync::{mpsc, oneshot};

use crate::{
    bot::InternalError,
    database::Database,
    tags::{EmojiTagLift, ScoredTagSuggestion},
    util::{Emoji, StickerId},
};

use super::TagManagerService;

#[derive(Clone)]
pub struct LiftService {
    tag_manager: TagManagerService,
    database: Database,
    last_computed: Arc<RwLock<DateTime<Utc>>>,
    lift: Arc<RwLock<Option<EmojiTagLift>>>,
    is_computing: Arc<AtomicBool>,
}

impl LiftService {
    #[tracing::instrument(skip(database, tag_manager))]
    pub async fn new(database: Database, tag_manager: TagManagerService) -> Self {
        let last_computed = Arc::new(RwLock::new(chrono::DateTime::<chrono::Utc>::MIN_UTC));
        let service = Self {
            tag_manager,
            database,
            last_computed,
            lift: Arc::new(RwLock::new(None)),
            is_computing: Arc::new(false.into()),
        };
        service.request_recompute().await;
        service
    }

    /// does not wait for completion
    pub async fn request_recompute(&self) {
        let should_recompute = {
            chrono::Utc::now() - *self.last_computed.read().unwrap() > chrono::Duration::minutes(5)
        };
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
                        let lift = tokio::task::spawn_blocking(move || {
                            span.in_scope(|| EmojiTagLift::generate(pairs))
                        })
                        .await
                        .unwrap();
                        *val.lift.write().unwrap() = Some(lift);
                        *val.last_computed.write().unwrap() = chrono::Utc::now();
                    }
                    Err(err) => tracing::error!("async task error: {err:?}"),
                }
                val.is_computing.store(false, Ordering::Release);
            });
        }
    }

    pub async fn suggest_tags_for_emojis(
        &self,
        emojis: Vec<Emoji>,
    ) -> Result<Vec<ScoredTagSuggestion>, InternalError> {
        let mut tags = Vec::new();
        for emoji in emojis.into_iter().unique() {
            tags.extend(self.suggest_tags_for_emoji(emoji).await?);
        }
        Ok(tags)
    }

    pub async fn suggest_emojis_for_tag(
        &self,
        tag: String,
    ) -> Result<Vec<ScoredTagSuggestion<Emoji>>, InternalError> {
        Ok(match *self.lift.read().unwrap() {
            Some(ref lift) => lift.emojis_for_tag(&tag),
            None => {
                tracing::warn!("lift is not computed yet");
                vec![]
            }
        })
    }

    pub async fn suggest_tags_for_emoji(
        &self,
        emoji: Emoji,
    ) -> Result<Vec<ScoredTagSuggestion>, InternalError> {
        Ok(match *self.lift.read().unwrap() {
            Some(ref lift) => lift.tags_for_emoji(&emoji),
            None => {
                tracing::warn!("lift is not computed yet");
                vec![]
            }
        })
    }
}
