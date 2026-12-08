use env::Env;
use itertools::Itertools;
use search::models::{SIGLIP2_SO400M, Store};
use serde::{Deserialize, Serialize};

use crate::background_tasks::{LiftService, TagManagerService};
use crate::bot::InternalError;
use crate::classifiers::tag_model::{LIKELY_YES_TARGETS, Levels, SURE_YES_TARGETS};
use crate::database::FeedRow;
use crate::message::shown_suggestions;
use crate::tags::suggest_tags;
use crate::util::{StickerFileId, StickerId};
use telegram::UserId;

use super::{ImportService, triage::thumbnail};

const RANDOM_CANDIDATES: i64 = 20;
const RANDOM_ROUNDS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagFeed {
    Random,
    New,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    SureYes,
    LikelyYes,
    Looser,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pick {
    pub tag: String,
    pub score: f32,
    pub level: Level,
    pub sure_yes: [Option<f32>; 5],
    pub likely_yes: [Option<f32>; 5],
}

#[derive(Debug, Clone, Serialize)]
pub struct WhatIfTargets {
    pub sure_yes: [f64; 5],
    pub likely_yes: [f64; 5],
    pub sure_yes_now: f64,
    pub likely_yes_now: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagFeedItem {
    pub file: String,
    pub sticker: String,
    pub set: String,
    pub title: Option<String>,
    pub at: String,
    pub thumbnail: String,
    pub tags: Vec<String>,
    pub picks: Vec<Pick>,
    pub suggestions: Vec<String>,
    pub targets: WhatIfTargets,
}

fn what_if(stored: [Option<f32>; 5], targets: [f64; 5], now: f64, current: Option<f32>) -> [Option<f32>; 5] {
    let mut thresholds = stored;
    for (threshold, target) in thresholds.iter_mut().zip(targets) {
        if threshold.is_none() && target.total_cmp(&now).is_eq() {
            *threshold = current;
        }
    }
    thresholds
}

impl<E: Env> ImportService<E> {
    async fn ensure_owner(&self) -> Result<UserId, InternalError> {
        let owner = self.config.get_admin_user_id();
        if self.database.get_user_by_id(owner).await?.is_none() {
            self.database
                .create_user(owner, self.config.default_blacklist.clone().into())
                .await?;
        }
        Ok(owner)
    }

    pub async fn tag_feed_next(
        &self,
        feed: TagFeed,
        before: Option<(String, String)>,
        exclude: Vec<String>,
        tag_manager: TagManagerService,
        lift: LiftService,
    ) -> Result<Option<TagFeedItem>, InternalError> {
        let owner = i64::from(self.config.get_admin_user_id());
        match feed {
            TagFeed::New => {
                let mut before = before;
                while let Some(row) = self
                    .database
                    .tag_feed_new(before.clone(), exclude.clone(), owner)
                    .await?
                {
                    before = Some((row.at.clone(), row.sticker.clone()));
                    if let Some(item) = self
                        .tag_feed_item(row, tag_manager.clone(), lift.clone())
                        .await?
                        .filter(|item| !item.picks.is_empty())
                    {
                        return Ok(Some(item));
                    }
                }
            }
            TagFeed::Random => {
                for _ in 0..RANDOM_ROUNDS {
                    for (file, _, _) in self.database.random_live_files(RANDOM_CANDIDATES).await? {
                        let Some(row) = self
                            .database
                            .feed_row(file)
                            .await?
                            .filter(|row| !row.banned && !exclude.contains(&row.file))
                        else {
                            continue;
                        };
                        if let Some(item) = self
                            .tag_feed_item(row, tag_manager.clone(), lift.clone())
                            .await?
                            .filter(|item| !item.picks.is_empty())
                        {
                            return Ok(Some(item));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    pub async fn tag_feed_file(
        &self,
        file: &str,
        tag_manager: TagManagerService,
        lift: LiftService,
    ) -> Result<Option<TagFeedItem>, InternalError> {
        match self.database.feed_row(file.to_owned()).await? {
            Some(row) if !row.banned => self.tag_feed_item(row, tag_manager, lift).await,
            _ => Ok(None),
        }
    }

    pub async fn tag_feed_vote(
        &self,
        file: &str,
        tag: String,
        vote: Option<bool>,
        tag_manager: TagManagerService,
        lift: LiftService,
    ) -> Result<Option<TagFeedItem>, InternalError> {
        let owner = self.ensure_owner().await?;
        let file_id = StickerFileId::from(file.to_owned());
        match vote {
            Some(true) => {
                self.database
                    .vote_on_files(vec![file_id], vec![tag], vec![], owner)
                    .await?;
            }
            Some(false) => self.database.set_own_vote(file_id, tag, owner, Some(-1)).await?,
            None => self.database.set_own_vote(file_id, tag, owner, None).await?,
        }
        self.tag_feed_file(file, tag_manager, lift).await
    }

    async fn tag_feed_item(
        &self,
        row: FeedRow,
        tag_manager: TagManagerService,
        lift: LiftService,
    ) -> Result<Option<TagFeedItem>, InternalError> {
        let file = StickerFileId::from(row.file.clone());
        if self.model.tag_model().is_none() {
            return Ok(None);
        }
        if self.store_configured(Store::Edge) {
            self.embed_file(&row.file, &SIGLIP2_SO400M).await?;
        }
        if self
            .database
            .feed_row(row.file.clone())
            .await?
            .is_none_or(|row| row.banned)
        {
            return Ok(None);
        }
        let Some((model, _, logits)) = self.model.logits(&file).await? else {
            return Ok(None);
        };
        let owner = self.config.get_admin_user_id();
        let view = self.database.get_user_tag_view(&file, owner).await?;
        let own = self.database.own_votes(file.clone(), owner).await?;
        let targets = WhatIfTargets {
            sure_yes: SURE_YES_TARGETS,
            likely_yes: LIKELY_YES_TARGETS,
            sure_yes_now: self.config.tag_sure_yes_precision,
            likely_yes_now: self.config.tag_likely_yes_precision,
        };
        let pick = |tag: &String, levels: &Levels, logit: f32| {
            let sure_yes = what_if(levels.sure_yes_what_if, targets.sure_yes, targets.sure_yes_now, levels.sure_yes);
            let likely_yes =
                what_if(levels.likely_yes_what_if, targets.likely_yes, targets.likely_yes_now, levels.likely_yes);
            let loosest = sure_yes.iter().chain(&likely_yes).flatten().copied().reduce(f32::min)?;
            let level = if levels.sure_yes.is_some_and(|t| logit >= t) {
                Level::SureYes
            } else if levels.likely_yes.is_some_and(|t| logit >= t) {
                Level::LikelyYes
            } else {
                Level::Looser
            };
            let probability = |thresholds: [Option<f32>; 5]| thresholds.map(|t| t.map(classifier::sigmoid));
            (logit >= loosest).then(|| Pick {
                tag: tag.clone(),
                score: classifier::sigmoid(logit),
                level,
                sure_yes: probability(sure_yes),
                likely_yes: probability(likely_yes),
            })
        };
        let picks = model
            .meta
            .tags
            .iter()
            .zip(&model.meta.levels)
            .zip(&logits)
            .filter(|((tag, _), _)| !view.contains(*tag) && !own.contains_key(*tag))
            .filter_map(|((tag, levels), &logit)| pick(tag, levels, logit))
            .sorted_by(|a, b| b.score.total_cmp(&a.score))
            .collect();
        let suggested = suggest_tags(
            &StickerId::from(row.sticker.clone()),
            tag_manager,
            self.database.clone(),
            lift,
            None,
            self.model.suggestions(&file).await?,
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Some(TagFeedItem {
            thumbnail: thumbnail(&row.sticker, false),
            suggestions: shown_suggestions(&view, &suggested),
            tags: view.into_iter().sorted().collect(),
            file: row.file,
            sticker: row.sticker,
            set: row.set,
            title: row.title,
            at: row.at,
            picks,
            targets,
        }))
    }
}
