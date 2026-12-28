use std::collections::BTreeSet;

use crate::bot::InternalError;
use crate::classifiers::moderation::is_held_out;
use db::{BanReason, FeedRow, PreviewFile, Priority};
use db::{StickerFileId, StickerSetId};
use env::{Env, Rng};
use itertools::Itertools;
use search::{Collection, models::SIGLIP2_SO400M};
use serde::{Deserialize, Serialize};

use super::ImportService;

const SIMILAR: usize = 10;
const SIMILAR_CANDIDATES: usize = 100;
const NEAR_MISS_SEEDS: usize = 3;
const NEAR_MISS_CANDIDATES: usize = 5;
const DISAGREEMENT_DRAWS: usize = 3;
const RANKED: i64 = 5000;
const PREVIEW: usize = 50;
const PREVIEW_CANDIDATES: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feed {
    Banned,
    New,
    NewlyBanned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RankedFeed {
    Extreme,
    AlmostBanned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedPick {
    NearMiss,
    Disagreement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Banned,
    Live,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeedItem {
    #[serde(flatten)]
    pub row: FeedRow,
    pub thumbnail: String,
    pub ban: Option<f32>,
    pub visible: Option<f32>,
    pub hide: Option<f32>,
    pub shadow: [Option<f32>; 3],
    pub trained_on: bool,
    pub pick: Option<FeedPick>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetFeed {
    pub set: String,
    pub title: Option<String>,
    pub removed: Option<(i64, String)>,
    pub queued: bool,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Ban,
    Allow,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewKind {
    Publish,
    Unpublish,
    Hide,
    Ban,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct PreviewSettings {
    pub model_votes: bool,
    pub sure_no: bool,
    pub min_votes: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagInfo {
    pub tag: String,
    pub average_precision: Option<f64>,
    pub sure_yes: Option<f32>,
    pub likely_yes: Option<f32>,
    pub sure_no: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub items: Vec<PreviewItem>,
    pub tag: Option<TagInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewItem {
    pub file: String,
    pub thumbnail: String,
    pub set: String,
    pub publish: Vec<String>,
    pub unpublish: Vec<String>,
    pub moderation: Option<PreviewKind>,
}

fn set_name(input: &str) -> &str {
    let input = input.trim();
    let input = input.rsplit_once("addstickers/").map_or(input, |(_, name)| name);
    input.split(['/', '?', '#']).next().unwrap_or_default()
}

pub(super) fn thumbnail(sticker: &str, banned: bool) -> String {
    if banned {
        format!("/api/banned-sticker/{sticker}/thumbnail.png")
    } else {
        format!("/files/stickers/{sticker}/thumbnail.png")
    }
}

impl<E: Env> ImportService<E> {
    pub async fn feed_next(
        &self,
        feed: Feed,
        before: Option<(String, String)>,
        exclude: Vec<String>,
    ) -> Result<Option<FeedItem>, InternalError> {
        if feed == Feed::Banned {
            let picked = match self.env.rng().next_u64() % 100 {
                0..40 => None,
                40..65 => self.feed_near_miss(&exclude).await?,
                65..90 => self.feed_disagreement(&exclude).await?,
                _ => self.feed_random_live(&exclude).await?,
            };
            if picked.is_some() {
                return Ok(picked);
            }
        }
        let row = match feed {
            Feed::Banned => self.database.feed_banned(exclude).await?,
            Feed::New => self.database.feed_new(before, exclude).await?,
            Feed::NewlyBanned => self.database.feed_newly_banned(before, exclude).await?,
        };
        match row {
            Some(row) => Ok(Some(self.feed_item(row, None).await?)),
            None => Ok(None),
        }
    }

    pub async fn feed_ranked(&self, feed: RankedFeed) -> Result<Vec<String>, InternalError> {
        let (Some(ban), _) = self.model.moderation_thresholds() else {
            return Ok(vec![]);
        };
        Ok(match feed {
            RankedFeed::Extreme => self.database.feed_extreme(ban, RANKED).await?,
            RankedFeed::AlmostBanned => self.database.feed_almost_banned(ban, RANKED).await?,
        })
    }

    pub async fn feed_set(&self, input: &str) -> Result<SetFeed, InternalError> {
        let name = set_name(input);
        if name.is_empty() {
            return Err(anyhow::anyhow!("no set name in {input:?}").into());
        }
        let found = self.database.find_set(name.to_owned()).await?;
        let set = found.as_ref().map_or_else(|| name.to_owned(), |found| found.id.clone());
        let queued = found
            .as_ref()
            .is_none_or(|found| found.reason.is_none() && found.fetching);
        if queued {
            self.queue_fetch(
                &StickerSetId::from(set.clone()),
                Priority::Person,
                Some(self.config.get_admin_user_id()),
                None,
            )
            .await?;
        }
        let files = self.database.set_feed_files(set.clone()).await?;
        let (title, removed) = found.map_or((None, None), |found| (found.title, found.reason.zip(found.removed_at)));
        Ok(SetFeed { set, title, removed, queued, files })
    }

    async fn feed_near_miss(&self, exclude: &[String]) -> Result<Option<FeedItem>, InternalError> {
        for _ in 0..NEAR_MISS_SEEDS {
            let Some(seed) = self.database.feed_banned(vec![]).await? else {
                return Ok(None);
            };
            let hits = self
                .nearest(&seed.file, &[Collection::Stickers], SIMILAR_CANDIDATES)
                .await?;
            for (file, _) in hits
                .into_iter()
                .filter(|(name, _)| !exclude.contains(name))
                .take(NEAR_MISS_CANDIDATES)
            {
                if let Some(row) = self.database.feed_row(file).await?.filter(|row| !row.banned) {
                    return Ok(Some(self.feed_item(row, Some(FeedPick::NearMiss)).await?));
                }
            }
        }
        Ok(None)
    }

    async fn feed_disagreement(&self, exclude: &[String]) -> Result<Option<FeedItem>, InternalError> {
        let (_, Some(visible)) = self.model.moderation_thresholds() else {
            return Ok(None);
        };
        for _ in 0..DISAGREEMENT_DRAWS {
            let old_banned = self.env.rng().next_u64() % 2 == 0;
            let Some(file) = self
                .database
                .feed_disagreement(old_banned, visible, exclude.to_vec())
                .await?
            else {
                continue;
            };
            if let Some(row) = self.database.feed_row(file).await? {
                return Ok(Some(self.feed_item(row, Some(FeedPick::Disagreement)).await?));
            }
        }
        Ok(None)
    }

    async fn feed_random_live(&self, exclude: &[String]) -> Result<Option<FeedItem>, InternalError> {
        let Some((file, ..)) = self
            .database
            .random_live_files(5)
            .await?
            .into_iter()
            .find(|(file, ..)| !exclude.contains(file))
        else {
            return Ok(None);
        };
        match self.database.feed_row(file).await? {
            Some(row) => Ok(Some(self.feed_item(row, None).await?)),
            None => Ok(None),
        }
    }

    pub async fn feed_file(&self, file: &str) -> Result<Option<FeedItem>, InternalError> {
        match self.database.feed_row(file.to_owned()).await? {
            Some(row) => Ok(Some(self.feed_item(row, None).await?)),
            None => Ok(None),
        }
    }

    async fn feed_item(&self, mut row: FeedRow, pick: Option<FeedPick>) -> Result<FeedItem, InternalError> {
        if row.score.is_none() {
            let scores = self
                .feed_score(&row)
                .await
                .inspect_err(|error| tracing::warn!(file = row.file, %error, "no moderation score for the feed"))
                .ok()
                .flatten();
            (row.score, row.hide_score) = (scores.map(|s| s.0), scores.map(|s| s.1));
        }
        let ((ban, visible), hide) = (self.model.moderation_thresholds(), self.model.hide_threshold());
        let trained_on = row.human
            && !is_held_out(&self.database.file_sets(row.file.clone()).await?, self.config.held_out_set_share);
        Ok(FeedItem {
            thumbnail: thumbnail(&row.sticker, row.banned),
            row,
            ban,
            visible,
            hide,
            shadow: self.model.shadow_thresholds(),
            trained_on,
            pick,
        })
    }

    async fn feed_score(&self, row: &FeedRow) -> Result<Option<(f32, f32)>, InternalError> {
        if self.model.moderation_model().is_none() || !self.edge.index().is_configured() {
            return Ok(None);
        }
        let collection = if row.banned {
            self.embed_banned(&row.sticker, &SIGLIP2_SO400M).await?;
            Collection::Banned
        } else {
            self.embed_file(&row.file, &SIGLIP2_SO400M, Priority::Person).await?;
            Collection::Stickers
        };
        let names = vec![row.file.clone()];
        let Some((_, vector)) = self
            .edge
            .index()
            .run(vec![], move |edge| edge.vectors(collection, &SIGLIP2_SO400M, &names))
            .await?
            .pop()
        else {
            return Ok(None);
        };
        let Some((score, hide, _)) = self.model.moderation_score(&vector) else {
            return Ok(None);
        };
        self.database
            .set_moderation_scores(vec![(row.file.clone(), score, hide)])
            .await?;
        Ok(Some((score, hide)))
    }

    async fn nearest(
        &self,
        file: &str,
        collections: &[Collection],
        limit: usize,
    ) -> Result<Vec<(String, f32)>, InternalError> {
        let names = vec![file.to_owned()];
        let mut vector = None;
        for collection in [Collection::Stickers, Collection::Banned] {
            let names = names.clone();
            vector = vector.or(self
                .edge
                .index()
                .run(vec![], move |edge| edge.vectors(collection, &SIGLIP2_SO400M, &names))
                .await?
                .pop()
                .map(|(_, v)| v));
        }
        let Some(vector) = vector else { return Ok(vec![]) };
        let mut hits = vec![];
        for &collection in collections {
            let vector = vector.clone();
            hits.extend(
                self.edge
                    .index()
                    .run(vec![], move |edge| edge.nearest_to(collection, &SIGLIP2_SO400M, vector, limit))
                    .await?,
            );
        }
        hits.retain(|(name, _)| name != file);
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        Ok(hits.into_iter().unique_by(|(name, _)| name.clone()).collect())
    }

    pub async fn feed_similar(
        &self,
        file: &str,
        side: Side,
        exclude: BTreeSet<String>,
    ) -> Result<Vec<String>, InternalError> {
        let banned = side == Side::Banned;
        let hits = self
            .nearest(
                file,
                &[if banned {
                    Collection::Banned
                } else {
                    Collection::Stickers
                }],
                SIMILAR_CANDIDATES,
            )
            .await?;
        let names = hits
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| name != file && !exclude.contains(name))
            .unique()
            .collect();
        Ok(self
            .database
            .triage_rows(names)
            .await?
            .into_iter()
            .filter(|r| r.banned == banned)
            .take(SIMILAR)
            .map(|r| r.file)
            .collect())
    }

    pub async fn confirm_triage(&self, decisions: Vec<(String, Decision)>) -> Result<(), InternalError> {
        for (file, decision) in decisions {
            let file_id = StickerFileId::from(file.clone());
            match decision {
                Decision::Ban if self.database.confirm_ban(file).await? == 0 => {
                    self.ban_file(&file_id, BanReason::Confirmed).await?
                }
                Decision::Ban => {}
                Decision::Allow => self.allow_file(&file_id).await?,
                Decision::Hide => self.hide_file(&file_id).await?,
            }
        }
        Ok(())
    }

    pub async fn model_preview(
        &self,
        kind: Option<PreviewKind>,
        settings: PreviewSettings,
        tag: Option<String>,
    ) -> Result<Preview, InternalError> {
        let ((ban, visible), hide) = (self.model.moderation_thresholds(), self.model.hide_threshold());
        let [ban, visible, hide] = [ban, visible, hide].map(|t| t.unwrap_or(f32::INFINITY));
        let files = self
            .database
            .preview_files(PREVIEW_CANDIDATES, settings.model_votes, settings.sure_no, settings.min_votes)
            .await?;
        let items = files.into_iter().filter_map(|file: PreviewFile| {
            let moderation = match file.score {
                Some(score) if !file.allowed && score >= ban => Some(PreviewKind::Ban),
                Some(score)
                    if !file.allowed
                        && !file.hidden
                        && (score >= visible || file.hide_score.is_some_and(|h| h >= hide)) =>
                {
                    Some(PreviewKind::Hide)
                }
                _ => None,
            };
            let only = |tags: Vec<String>| {
                tags.into_iter()
                    .filter(|t| tag.as_ref().is_none_or(|tag| t == tag))
                    .collect_vec()
            };
            let publish = only(file.switched.difference(&file.current).cloned().collect());
            let unpublish = only(file.current.difference(&file.switched).cloned().collect());
            let moderation = moderation.filter(|_| tag.is_none());
            let wanted = match kind {
                None => moderation.is_some() || !publish.is_empty() || !unpublish.is_empty(),
                Some(PreviewKind::Publish) => !publish.is_empty(),
                Some(PreviewKind::Unpublish) => !unpublish.is_empty(),
                Some(kind) => moderation == Some(kind),
            };
            wanted.then(|| PreviewItem {
                thumbnail: thumbnail(&file.sticker, false),
                file: file.file,
                set: file.set,
                publish,
                unpublish,
                moderation,
            })
        });
        let items = items.take(PREVIEW).collect();
        let info = tag.clone().and_then(|tag| {
            let model = self.model.tag_model()?;
            let levels = model.meta.levels[model.meta.tags.iter().position(|t| *t == tag)?];
            let probability = |logit: Option<f32>| logit.map(classifier::sigmoid);
            Some(TagInfo {
                tag,
                average_precision: levels.average_precision,
                sure_yes: probability(levels.sure_yes),
                likely_yes: probability(levels.likely_yes),
                sure_no: probability(levels.sure_no),
            })
        });
        Ok(Preview { items, tag: info })
    }
}
