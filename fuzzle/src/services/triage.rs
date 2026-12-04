use std::collections::BTreeSet;

use env::Env;
use itertools::Itertools;
use search::{Collection, models::{SIGLIP2_SO400M, Store}};
use serde::{Deserialize, Serialize};

use crate::background_tasks::TagManagerService;
use crate::bot::InternalError;
use crate::tags::clip_suggestions;
use env::Rng as _;
use crate::database::{BanReason, PreviewFile, TriageRow, TriageSource};
use crate::util::{StickerFileId, StickerId, StickerSetId};

use super::ImportService;

const BATCH: i64 = 100;
const NEIGHBOURS: usize = 1_000;
const NEAREST: usize = 10;
const PREVIEW: usize = 50;
const PREVIEW_CANDIDATES: i64 = 500;
const TAG_CHECK: usize = 20;
const TAG_CHECK_TOP: usize = 5;

#[derive(Debug, Clone, Serialize)]
pub struct TriageItem {
    #[serde(flatten)]
    pub row: TriageRow,
    pub thumbnail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Neighbour {
    pub file: String,
    pub thumbnail: Option<String>,
    pub similarity: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Neighbours {
    pub ban: Option<Neighbour>,
    pub allowed: Option<Neighbour>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Ban,
    Allow,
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
pub struct CheckedTag {
    pub tag: String,
    pub model: bool,
    pub clip: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagCheckItem {
    pub file: String,
    pub set: String,
    pub thumbnail: String,
    pub tags: Vec<CheckedTag>,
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

fn thumbnail(sticker: &str, banned: bool) -> String {
    if banned { format!("/api/banned-sticker/{sticker}/thumbnail.png") } else { format!("/files/stickers/{sticker}/thumbnail.png") }
}

impl<E: Env> ImportService<E> {
    fn item(row: TriageRow) -> TriageItem {
        TriageItem { thumbnail: thumbnail(&row.sticker, row.banned), row }
    }

    pub async fn triage_batch(&self, source: TriageSource) -> Result<Vec<TriageItem>, InternalError> {
        let (ban, visible) = self.model.moderation_thresholds();
        let mut rows = self.database.triage_batch(source, visible.unwrap_or(f32::INFINITY), ban.unwrap_or(f32::INFINITY), BATCH).await?;
        if source == TriageSource::ClipVsClassifier && self.store_configured(Store::Server) {
            let mut kept = vec![];
            for row in rows {
                let clip = if row.banned { None } else { self.vector_db.get_sticker_clip_vector(StickerFileId::from(row.file.clone())).await? };
                let agrees = match clip {
                    Some(clip) => self.similarity_rule_bans(clip, &StickerId::from(row.sticker.clone()), &StickerSetId::from(row.set.clone())).await?,
                    None => false,
                };
                if !agrees {
                    kept.push(row);
                }
            }
            rows = kept;
        }
        Ok(rows.into_iter().map(Self::item).collect())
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

    pub async fn triage_neighbours(&self, file: &str) -> Result<Neighbours, InternalError> {
        let banned = self.nearest(file, &[Collection::Banned], NEIGHBOURS).await?;
        let stickers = self.nearest(file, &[Collection::Stickers], NEIGHBOURS).await?;
        let (ban, _) = self.database.first_human_decisions(banned.iter().map(|(name, _)| name.clone()).collect()).await?;
        let (_, allowed) = self.database.first_human_decisions(stickers.iter().map(|(name, _)| name.clone()).collect()).await?;
        let similarity = |hits: &[(String, f32)], name: &String| hits.iter().find(|(n, _)| n == name).map_or(0.0, |(_, s)| *s);
        let ban = match ban {
            Some(file) => {
                let sticker = self.database.get_banned_sticker_by_sticker_file_id(&StickerFileId::from(file.clone())).await?;
                Some(Neighbour { similarity: similarity(&banned, &file), thumbnail: sticker.map(|s| thumbnail(&s.id.to_string(), true)), file })
            }
            None => None,
        };
        let allowed = match allowed {
            Some(file) => {
                let sticker = self.database.get_some_sticker_by_file_id(&StickerFileId::from(file.clone())).await?;
                Some(Neighbour { similarity: similarity(&stickers, &file), thumbnail: sticker.map(|s| thumbnail(&s.id.to_string(), false)), file })
            }
            None => None,
        };
        Ok(Neighbours { ban, allowed })
    }

    pub async fn nearest_undecided(&self, file: &str, exclude: BTreeSet<String>) -> Result<Vec<TriageItem>, InternalError> {
        let hits = self.nearest(file, &[Collection::Stickers, Collection::Banned], 100).await?;
        let names = hits.into_iter().map(|(name, _)| name).filter(|name| !exclude.contains(name)).collect();
        Ok(self.database.triage_rows(names).await?.into_iter().take(NEAREST).map(Self::item).collect())
    }

    pub async fn confirm_triage(&self, decisions: Vec<(String, Decision)>) -> Result<(), InternalError> {
        for (file, decision) in decisions {
            let file_id = StickerFileId::from(file.clone());
            match decision {
                Decision::Ban if self.database.confirm_ban(file).await? == 0 => self.ban_file(&file_id, 0.0, BanReason::Confirmed).await?,
                Decision::Ban => {}
                Decision::Allow => self.allow_file(&file_id).await?,
            }
        }
        Ok(())
    }

    pub async fn model_preview(&self, kind: Option<PreviewKind>, settings: PreviewSettings, tag: Option<String>) -> Result<Preview, InternalError> {
        let (ban, visible) = self.model.moderation_thresholds();
        let (ban, visible) = if settings.classifier { (ban.unwrap_or(f32::INFINITY), visible.unwrap_or(f32::INFINITY)) } else { (f32::INFINITY, f32::INFINITY) };
        let files = self.database.preview_files(PREVIEW_CANDIDATES, settings.model_votes, settings.sure_no, settings.min_votes).await?;
        let items = files.into_iter().filter_map(|file: PreviewFile| {
            let moderation = match file.score {
                Some(score) if !file.allowed && score >= ban => Some(PreviewKind::Ban),
                Some(score) if !file.allowed && !file.hidden && score >= visible => Some(PreviewKind::Hide),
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

    fn shuffle<T>(&self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, (self.env.rng().next_u64() % (i as u64 + 1)) as usize);
        }
    }

    pub async fn tag_check_batch(&self, tag_manager: TagManagerService) -> Result<Vec<TagCheckItem>, InternalError> {
        let mut items = vec![];
        for (file, sticker, set) in self.database.random_live_files(4 * TAG_CHECK as i64).await? {
            if items.len() == TAG_CHECK {
                break;
            }
            let file_id = StickerFileId::from(file.clone());
            let Some((model, _)) = self.model.suggestions(&file_id).await? else { continue };
            let public = self.database.get_sticker_tags_by_file_id(&file_id).await?;
            let clip = if self.store_configured(Store::Server) {
                clip_suggestions(&file_id, &public, &self.database, &self.vector_db, tag_manager.clone()).await?
            } else {
                vec![]
            };
            let model = model.into_iter().map(|(tag, _)| tag).take(TAG_CHECK_TOP).collect_vec();
            let clip = clip.into_iter().take(TAG_CHECK_TOP).collect_vec();
            let mut tags = model.iter().chain(&clip).unique().map(|tag| CheckedTag { model: model.contains(tag), clip: clip.contains(tag), tag: tag.clone() }).collect_vec();
            self.shuffle(&mut tags);
            items.push(TagCheckItem { thumbnail: thumbnail(&sticker, false), file, set, tags });
        }
        Ok(items)
    }

    pub async fn confirm_tag_check(&self, decisions: Vec<(String, String, bool)>) -> Result<(), InternalError> {
        let owner = self.config.get_admin_user_id();
        if self.database.get_user_by_id(owner).await?.is_none() {
            self.database.create_user(owner, self.config.default_blacklist.clone().into()).await?;
        }
        let mut by_file: std::collections::BTreeMap<String, (Vec<String>, Vec<String>)> = std::collections::BTreeMap::new();
        for (file, tag, right) in decisions {
            let (add, remove) = by_file.entry(file).or_default();
            if right { add.push(tag) } else { remove.push(tag) }
        }
        for (file, (add, remove)) in by_file {
            self.database.vote_on_files(vec![StickerFileId::from(file)], add, remove, owner).await?;
        }
        Ok(())
    }
}
