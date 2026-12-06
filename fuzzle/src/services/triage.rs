use std::collections::BTreeSet;

use env::{Env, Rng};
use itertools::Itertools;
use search::{Collection, models::{SIGLIP2_SO400M, Store}};
use serde::{Deserialize, Serialize};

use crate::bot::InternalError;
use crate::classifiers::moderation::is_held_out;
use crate::database::{BanReason, FeedRow, PreviewFile};
use crate::util::{StickerFileId, StickerId, StickerSetId};

use super::{ImportService, OldRule, import_service::OLD_RULE_LOWEST};

const SIMILAR: usize = 10;
const SIMILAR_CANDIDATES: usize = 100;
const NEAR_MISS_SEEDS: usize = 3;
const NEAR_MISS_CANDIDATES: usize = 5;
const DISAGREEMENT_DRAWS: usize = 3;
const PREVIEW: usize = 50;
const PREVIEW_CANDIDATES: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feed {
    Banned,
    New,
    NewlyBanned,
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
    pub old: Option<OldRule>,
    pub ban: Option<f32>,
    pub visible: Option<f32>,
    pub hide: Option<f32>,
    pub trained_on: bool,
    pub pick: Option<FeedPick>,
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
    pub classifier: bool,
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

pub(super) fn thumbnail(sticker: &str, banned: bool) -> String {
    if banned { format!("/api/banned-sticker/{sticker}/thumbnail.png") } else { format!("/files/stickers/{sticker}/thumbnail.png") }
}

impl<E: Env> ImportService<E> {
    pub async fn feed_next(&self, feed: Feed, before: Option<(String, String)>, exclude: Vec<String>) -> Result<Option<FeedItem>, InternalError> {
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

    async fn feed_near_miss(&self, exclude: &[String]) -> Result<Option<FeedItem>, InternalError> {
        let clip = self.store_configured(Store::Server);
        for _ in 0..NEAR_MISS_SEEDS {
            let Some(seed) = self.database.feed_banned(vec![]).await? else { return Ok(None) };
            let hits = self.similar_hits(&seed, &[Collection::Stickers]).await?;
            let candidates = hits.into_iter().filter(|(name, score)| *name != seed.file && !exclude.contains(name) && (!clip || *score >= OLD_RULE_LOWEST)).map(|(name, _)| name).unique().take(NEAR_MISS_CANDIDATES).collect_vec();
            for file in candidates {
                let Some(row) = self.database.feed_row(file).await?.filter(|row| !row.banned) else { continue };
                let item = self.feed_item(row, Some(FeedPick::NearMiss)).await?;
                if !item.old.as_ref().is_some_and(OldRule::bans) {
                    return Ok(Some(item));
                }
            }
        }
        Ok(None)
    }

    async fn feed_disagreement(&self, exclude: &[String]) -> Result<Option<FeedItem>, InternalError> {
        let (_, Some(visible)) = self.model.moderation_thresholds() else { return Ok(None) };
        for _ in 0..DISAGREEMENT_DRAWS {
            let old_banned = self.env.rng().next_u64() % 2 == 0;
            let Some(file) = self.database.feed_disagreement(old_banned, visible, exclude.to_vec()).await? else { continue };
            let Some(row) = self.database.feed_row(file).await? else { continue };
            let item = self.feed_item(row, Some(FeedPick::Disagreement)).await?;
            if item.old.as_ref().is_none_or(|old| old.bans() == old_banned) {
                return Ok(Some(item));
            }
        }
        Ok(None)
    }

    async fn feed_random_live(&self, exclude: &[String]) -> Result<Option<FeedItem>, InternalError> {
        let Some((file, ..)) = self.database.random_live_files(5).await?.into_iter().find(|(file, ..)| !exclude.contains(file)) else { return Ok(None) };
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
        let old = match self.feed_clip(&row).await {
            Ok(Some(clip)) => {
                let sticker = StickerId::from(row.sticker.clone());
                Some(self.similarity_rule(clip, &sticker, &StickerSetId::from(row.set.clone()), &StickerFileId::from(row.file.clone()), OLD_RULE_LOWEST).await?)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(file = row.file, %error, "no CLIP vector for the feed");
                None
            }
        };
        if row.score.is_none() {
            let scores = self.feed_score(&row).await.inspect_err(|error| tracing::warn!(file = row.file, %error, "no moderation score for the feed")).ok().flatten();
            (row.score, row.hide_score) = (scores.map(|s| s.0), scores.map(|s| s.1));
        }
        let ((ban, visible), hide) = (self.model.moderation_thresholds(), self.model.hide_threshold());
        let trained_on = row.human && !is_held_out(&self.database.file_sets(row.file.clone()).await?, self.config.held_out_set_share);
        Ok(FeedItem { thumbnail: thumbnail(&row.sticker, row.banned), row, old, ban, visible, hide, trained_on, pick })
    }

    async fn feed_clip(&self, row: &FeedRow) -> Result<Option<Vec<f32>>, InternalError> {
        if !self.store_configured(Store::Server) {
            return Ok(None);
        }
        let file = StickerFileId::from(row.file.clone());
        let stored = if row.banned { self.vector_db.get_banned_sticker_clip_vector(file.clone()).await? } else { self.vector_db.get_sticker_clip_vector(file.clone()).await? };
        if stored.is_some() {
            return Ok(stored);
        }
        let (kind, source, thumbnail) = if row.banned {
            let banned = self.database.get_banned_sticker_by_sticker_id(&StickerId::from(row.sticker.clone())).await?.ok_or_else(|| anyhow::anyhow!("banned sticker {} not found", row.sticker))?;
            (banned.sticker_type, banned.telegram_file_identifier, banned.thumbnail_file_id)
        } else {
            let sticker = self.database.get_sticker_by_id(&StickerId::from(row.sticker.clone())).await?.ok_or_else(|| anyhow::anyhow!("sticker {} not found", row.sticker))?;
            let file = self.database.get_sticker_files_by_ids(&[file]).await?.pop().ok_or_else(|| anyhow::anyhow!("file {} not found", row.file))?;
            (file.sticker_type, sticker.telegram_file_identifier, file.thumbnail_file_id)
        };
        Ok(Some(self.download_and_embed(kind, &source, &thumbnail).await?))
    }

    async fn feed_score(&self, row: &FeedRow) -> Result<Option<(f32, f32)>, InternalError> {
        if self.model.moderation_model().is_none() || !self.store_configured(Store::Edge) {
            return Ok(None);
        }
        let collection = if row.banned {
            self.embed_banned(&row.sticker, &SIGLIP2_SO400M).await?;
            Collection::Banned
        } else {
            self.embed_file(&row.file, &SIGLIP2_SO400M).await?;
            Collection::Stickers
        };
        let names = vec![row.file.clone()];
        let Some((_, vector)) = self.edge.index().run(vec![], move |edge| edge.vectors(collection, &SIGLIP2_SO400M, &names)).await?.pop() else { return Ok(None) };
        let Some((score, hide, _)) = self.model.moderation_score(&vector) else { return Ok(None) };
        self.database.set_moderation_scores(vec![(row.file.clone(), score, hide)]).await?;
        Ok(Some((score, hide)))
    }

    async fn nearest(&self, file: &str, collections: &[Collection], limit: usize) -> Result<Vec<(String, f32)>, InternalError> {
        let names = vec![file.to_owned()];
        let mut vector = None;
        for collection in [Collection::Stickers, Collection::Banned] {
            let names = names.clone();
            vector = vector.or(self.edge.index().run(vec![], move |edge| edge.vectors(collection, &SIGLIP2_SO400M, &names)).await?.pop().map(|(_, v)| v));
        }
        let Some(vector) = vector else { return Ok(vec![]) };
        let mut hits = vec![];
        for &collection in collections {
            let vector = vector.clone();
            hits.extend(self.edge.index().run(vec![], move |edge| edge.nearest_to(collection, &SIGLIP2_SO400M, vector, limit)).await?);
        }
        hits.retain(|(name, _)| name != file);
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        Ok(hits.into_iter().unique_by(|(name, _)| name.clone()).collect())
    }

    async fn clip_nearest(&self, row: &FeedRow, collections: &[Collection]) -> Result<Vec<(String, f32)>, InternalError> {
        let Some(clip) = self.feed_clip(row).await? else { return Ok(vec![]) };
        let mut hits = vec![];
        for collection in collections {
            let found = match collection {
                Collection::Banned => self.vector_db.find_banned_stickers_given_vector(clip.clone(), SIMILAR_CANDIDATES as u64, None).await?,
                _ => self.vector_db.find_stickers_given_vector(clip.clone(), SIMILAR_CANDIDATES as u64, 0, None).await?,
            };
            hits.extend(found.into_iter().map(|m| (m.file_hash.to_string(), m.score)));
        }
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        Ok(hits)
    }

    async fn similar_hits(&self, row: &FeedRow, collections: &[Collection]) -> Result<Vec<(String, f32)>, InternalError> {
        if self.store_configured(Store::Server) { self.clip_nearest(row, collections).await } else { self.nearest(&row.file, collections, SIMILAR_CANDIDATES).await }
    }

    pub async fn feed_similar(&self, file: &str, side: Side, exclude: BTreeSet<String>) -> Result<Vec<String>, InternalError> {
        let Some(row) = self.database.feed_row(file.to_owned()).await? else { return Ok(vec![]) };
        let banned = side == Side::Banned;
        let hits = self.similar_hits(&row, &[if banned { Collection::Banned } else { Collection::Stickers }]).await?;
        let names = hits.into_iter().map(|(name, _)| name).filter(|name| name != file && !exclude.contains(name)).unique().collect();
        Ok(self.database.triage_rows(names).await?.into_iter().filter(|r| r.banned == banned).take(SIMILAR).map(|r| r.file).collect())
    }

    pub async fn confirm_triage(&self, decisions: Vec<(String, Decision)>) -> Result<(), InternalError> {
        for (file, decision) in decisions {
            let file_id = StickerFileId::from(file.clone());
            match decision {
                Decision::Ban if self.database.confirm_ban(file).await? == 0 => self.ban_file(&file_id, 0.0, BanReason::Confirmed).await?,
                Decision::Ban => {}
                Decision::Allow => self.allow_file(&file_id).await?,
                Decision::Hide => self.hide_file(&file_id).await?,
            }
        }
        Ok(())
    }

    pub async fn model_preview(&self, kind: Option<PreviewKind>, settings: PreviewSettings, tag: Option<String>) -> Result<Preview, InternalError> {
        let ((ban, visible), hide) = (self.model.moderation_thresholds(), self.model.hide_threshold());
        let [ban, visible, hide] = [ban, visible, hide].map(|t| t.filter(|_| settings.classifier).unwrap_or(f32::INFINITY));
        let files = self.database.preview_files(PREVIEW_CANDIDATES, settings.model_votes, settings.sure_no, settings.min_votes).await?;
        let items = files.into_iter().filter_map(|file: PreviewFile| {
            let moderation = match file.score {
                Some(score) if !file.allowed && score >= ban => Some(PreviewKind::Ban),
                Some(score) if !file.allowed && !file.hidden && (score >= visible || file.hide_score.is_some_and(|h| h >= hide)) => Some(PreviewKind::Hide),
                _ => None,
            };
            let only = |tags: Vec<String>| tags.into_iter().filter(|t| tag.as_ref().is_none_or(|tag| t == tag)).collect_vec();
            let publish = only(file.switched.difference(&file.current).cloned().collect());
            let unpublish = only(file.current.difference(&file.switched).cloned().collect());
            let moderation = moderation.filter(|_| tag.is_none());
            let wanted = match kind {
                None => moderation.is_some() || !publish.is_empty() || !unpublish.is_empty(),
                Some(PreviewKind::Publish) => !publish.is_empty(),
                Some(PreviewKind::Unpublish) => !unpublish.is_empty(),
                Some(kind) => moderation == Some(kind),
            };
            wanted.then(|| PreviewItem { thumbnail: thumbnail(&file.sticker, false), file: file.file, set: file.set, publish, unpublish, moderation })
        });
        let items = items.take(PREVIEW).collect();
        let info = tag.clone().and_then(|tag| {
            let model = self.model.tag_model()?;
            let levels = model.meta.levels[model.meta.tags.iter().position(|t| *t == tag)?];
            let probability = |logit: Option<f32>| logit.map(classifier::sigmoid);
            Some(TagInfo { tag, average_precision: levels.average_precision, sure_yes: probability(levels.sure_yes), likely_yes: probability(levels.likely_yes), sure_no: probability(levels.sure_no) })
        });
        Ok(Preview { items, tag: info })
    }
}
