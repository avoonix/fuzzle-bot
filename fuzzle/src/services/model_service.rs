use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Instant;

use chrono::{NaiveDate, NaiveDateTime, Timelike};
use env::{Clock, Env};
use itertools::Itertools;
use search::{Collection, EdgeIndex, models::SIGLIP2_SO400M};

use crate::Config;
use crate::bot::InternalError;
use crate::classifiers::moderation::{
    self, Band, Label, ModerationFile, ModerationModel, ModerationTargets, train_moderation_model,
};
use crate::classifiers::tag_model::{TagFile, TagModel, Targets, is_held_out, train_tag_model};
use crate::database::{Database, TagInput, TagScorer};
use crate::util::StickerFileId;

const GATE_MARGIN: f64 = 1.0;
const RESCORE_BATCH: usize = 100;
const VECTOR_BATCH: usize = 1_000;
const TAG_MODEL: &str = "tag_model";
const MODERATION_MODEL: &str = "moderation_model";

fn worse(new: Option<f64>, old: Option<f64>) -> bool {
    old.is_some_and(|old| new.is_none_or(|new| new < old - GATE_MARGIN))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Training {
    NotDue,
    NoData,
    Accepted,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trained {
    pub tags: Training,
    pub moderation: Training,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RetrainStatus {
    pub running: bool,
    pub started: Option<NaiveDateTime>,
    pub finished: Option<NaiveDateTime>,
    pub tags: Option<Training>,
    pub moderation: Option<Training>,
}

type Shared<T = TagModel> = Arc<RwLock<Option<Arc<T>>>>;

#[derive(Clone)]
pub struct ModelService<E: Env> {
    env: E,
    database: Database,
    edge: EdgeIndex,
    config: Arc<Config>,
    tag: Shared,
    moderation: Shared<ModerationModel>,
    trained_on: Arc<Mutex<Option<NaiveDate>>>,
    retrain: Arc<Mutex<RetrainStatus>>,
}

struct Scorer {
    edge: EdgeIndex,
    tag: Shared,
}

impl TagScorer for Scorer {
    fn votes(&self, inputs: &[TagInput]) -> Vec<BTreeMap<String, i64>> {
        let Some(model) = self.tag.read().unwrap_or_else(PoisonError::into_inner).clone() else {
            return vec![BTreeMap::new(); inputs.len()];
        };
        let files = inputs.iter().map(|input| input.file.clone()).collect_vec();
        let vectors: HashMap<String, Vec<f32>> = match self
            .edge
            .blocking(vec![], |edge| edge.vectors(Collection::Stickers, &SIGLIP2_SO400M, &files))
        {
            Ok(vectors) => vectors.into_iter().collect(),
            Err(error) => {
                tracing::warn!(%error, "no vectors for scoring");
                HashMap::new()
            }
        };
        inputs
            .iter()
            .map(|input| {
                vectors.get(&input.file).map_or_else(BTreeMap::new, |vector| {
                    model.votes(&model.logits(vector, &input.tags, &input.emojis), &input.yes)
                })
            })
            .collect()
    }
}

impl<E: Env> ModelService<E> {
    pub fn new(env: E, database: Database, edge: EdgeIndex, config: Arc<Config>) -> Self {
        let service = Self {
            env,
            database,
            edge,
            config,
            tag: Shared::default(),
            moderation: Shared::default(),
            trained_on: Arc::default(),
            retrain: Arc::default(),
        };
        if let Some(bytes) = service.read(TAG_MODEL) {
            match TagModel::from_bytes(&bytes) {
                Ok(model) => service.set(Some(model)),
                Err(error) => tracing::error!(%error, "the tag model file can't be read"),
            }
        }
        if let Some(bytes) = service.read(MODERATION_MODEL) {
            match ModerationModel::from_bytes(&bytes) {
                Ok(model) => service.set_moderation(model),
                Err(error) => tracing::error!(%error, "the moderation model file can't be read"),
            }
        }
        service.database.set_tag_scorer(Some(Arc::new(Scorer {
            edge: service.edge.clone(),
            tag: service.tag.clone(),
        })));
        service
    }

    fn path(&self, name: &str, previous: bool) -> PathBuf {
        let dir = PathBuf::from(&self.config.db_file_path)
            .parent()
            .map(PathBuf::from)
            .unwrap_or_default();
        dir.join(if previous {
            format!("{name}.previous.bin")
        } else {
            format!("{name}.bin")
        })
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        match std::fs::read(self.path(name, false)) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                tracing::error!(%error, name, "a model file can't be read");
                None
            }
        }
    }

    fn save(&self, name: &str, bytes: Vec<u8>) -> Result<(), InternalError> {
        let (path, previous) = (self.path(name, false), self.path(name, true));
        let written = path.with_extension("bin.new");
        std::fs::write(&written, bytes).map_err(|e| anyhow::anyhow!(e))?;
        if path.exists() {
            std::fs::rename(&path, &previous).map_err(|e| anyhow::anyhow!(e))?;
        }
        std::fs::rename(&written, &path).map_err(|e| anyhow::anyhow!(e))?;
        Ok(())
    }

    fn set_moderation(&self, model: ModerationModel) {
        for (name, value) in [
            ("auc", model.meta.auc),
            ("precision", model.meta.precision),
            ("hide_auc", model.meta.hide_auc),
            ("hide_precision", model.meta.hide_precision),
        ] {
            metrics::gauge!("fuzzle_moderation_model", "metric" => name).set(value.unwrap_or(f64::NAN));
        }
        *self.moderation.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(model));
    }

    pub fn moderation_model(&self) -> Option<Arc<ModerationModel>> {
        self.moderation.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set(&self, model: Option<TagModel>) {
        if let Some(model) = &model {
            for (condition, map) in [
                ("no_tags", model.meta.map_no_tags),
                ("full_context", model.meta.map_full),
            ] {
                metrics::gauge!("fuzzle_tag_model_map", "condition" => condition).set(map.unwrap_or_default());
            }
            metrics::gauge!("fuzzle_tag_model_tags").set(model.meta.tags.len() as f64);
            for (tag, levels) in model.meta.tags.iter().zip(&model.meta.levels) {
                for (level, logit) in [
                    ("sure_yes", levels.sure_yes),
                    ("likely_yes", levels.likely_yes),
                    ("sure_no", levels.sure_no),
                ] {
                    metrics::gauge!("fuzzle_tag_model_threshold", "tag" => tag.clone(), "level" => level)
                        .set(logit.map_or(f64::NAN, |l| f64::from(classifier::sigmoid(l))));
                }
                metrics::gauge!("fuzzle_tag_model_average_precision", "tag" => tag.clone())
                    .set(levels.average_precision.unwrap_or(f64::NAN));
            }
            for level in ["sure_yes", "likely_yes", "sure_no"] {
                let count = model.meta.levels.iter().filter(|l| match level {
                    "sure_yes" => l.sure_yes.is_some(),
                    "likely_yes" => l.likely_yes.is_some(),
                    _ => l.sure_no.is_some(),
                });
                metrics::gauge!("fuzzle_tag_model_tags_with_level", "level" => level).set(count.count() as f64);
            }
        }
        *self.tag.write().unwrap_or_else(PoisonError::into_inner) = model.map(Arc::new);
    }

    pub fn tag_model(&self) -> Option<Arc<TagModel>> {
        self.tag.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn targets(&self) -> Targets {
        Targets {
            sure_yes: self.config.tag_sure_yes_precision,
            likely_yes: self.config.tag_likely_yes_precision,
            sure_no: self.config.tag_sure_no_precision,
            min_yes_tags: self.config.tag_negatives_min_yes_tags,
        }
    }

    pub fn request_retrain(&self) -> bool {
        let mut status = self.retrain.lock().unwrap_or_else(PoisonError::into_inner);
        if status.running {
            return false;
        }
        status.running = true;
        true
    }

    pub fn retrain_status(&self) -> RetrainStatus {
        self.retrain.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub async fn step(&self) -> Result<Trained, InternalError> {
        let now = self.env.clock().now().naive_utc();
        {
            let mut trained_on = self.trained_on.lock().unwrap_or_else(PoisonError::into_inner);
            let first = trained_on.is_none() && (self.tag_model().is_none() || self.moderation_model().is_none());
            let nightly = now.hour() == self.config.training_hour_utc && *trained_on != Some(now.date());
            let requested = self.retrain.lock().unwrap_or_else(PoisonError::into_inner).running;
            if !first && !nightly && !requested {
                return Ok(Trained {
                    tags: Training::NotDue,
                    moderation: Training::NotDue,
                });
            }
            if !requested {
                *trained_on = Some(now.date());
            }
        }
        *self.retrain.lock().unwrap_or_else(PoisonError::into_inner) = RetrainStatus {
            running: true,
            started: Some(now),
            ..RetrainStatus::default()
        };
        let trained = self.train_all(now).await;
        let mut status = self.retrain.lock().unwrap_or_else(PoisonError::into_inner);
        status.running = false;
        status.finished = Some(self.env.clock().now().naive_utc());
        if let Ok(trained) = &trained {
            (status.tags, status.moderation) = (Some(trained.tags), Some(trained.moderation));
        }
        trained
    }

    async fn train_all(&self, now: NaiveDateTime) -> Result<Trained, InternalError> {
        let start = Instant::now();
        let tags = self.train(now).await?;
        let moderation = self.train_moderation(now).await?;
        metrics::gauge!("fuzzle_tag_model_training_seconds").set(start.elapsed().as_secs_f64());
        metrics::counter!("fuzzle_tag_model_trainings_total", "result" => format!("{tags:?}")).increment(1);
        metrics::counter!("fuzzle_moderation_model_trainings_total", "result" => format!("{moderation:?}"))
            .increment(1);
        self.rescore_all().await?;
        self.score_moderation_all().await?;
        Ok(Trained { tags, moderation })
    }

    async fn named_vectors(
        &self,
        collection: Collection,
        names: Vec<String>,
    ) -> Result<HashMap<String, Vec<f32>>, InternalError> {
        let mut vectors = HashMap::new();
        for chunk in names.chunks(VECTOR_BATCH) {
            let chunk = chunk.to_vec();
            vectors.extend(
                self.edge
                    .run(vec![], move |edge| edge.vectors(collection, &SIGLIP2_SO400M, &chunk))
                    .await?,
            );
        }
        Ok(vectors)
    }

    async fn train_moderation(&self, now: NaiveDateTime) -> Result<Training, InternalError> {
        let labels = self.database.moderation_labels().await?;
        let bad = self
            .named_vectors(
                Collection::Banned,
                labels
                    .iter()
                    .filter(|l| l.label == Label::Bad)
                    .map(|l| l.file.clone())
                    .collect(),
            )
            .await?;
        let live = self
            .named_vectors(
                Collection::Stickers,
                labels
                    .iter()
                    .filter(|l| l.label != Label::Bad)
                    .map(|l| l.file.clone())
                    .collect(),
            )
            .await?;
        let config = self.config.clone();
        let current = self.moderation_model();
        let (candidate, current) = env::blocking(move || {
            let files = labels
                .iter()
                .filter_map(|l| {
                    Some(ModerationFile {
                        sets: &l.sets,
                        vector: if l.label == Label::Bad {
                            bad.get(&l.file)?
                        } else {
                            live.get(&l.file)?
                        },
                        label: l.label,
                    })
                })
                .collect_vec();
            let held_out = files
                .iter()
                .filter(|file| moderation::is_held_out(file.sets, config.held_out_set_share))
                .collect_vec();
            let targets = ModerationTargets {
                ban_precision: config.ban_precision,
                visible_recall: config.visible_ban_recall,
                hide_precision: config.hide_precision,
            };
            let current = current.map(|model| model.evaluate(&held_out, targets));
            let candidate =
                train_moderation_model(&files, config.held_out_set_share, &config.training_options(), targets, now);
            (candidate, current)
        })
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        let Some(candidate) = candidate else {
            return Ok(Training::NoData);
        };
        if let Some(current) = current
            && (worse(candidate.meta.auc, current.auc) || worse(candidate.meta.precision, current.precision))
        {
            tracing::warn!(new = ?(candidate.meta.auc, candidate.meta.precision), current = ?(current.auc, current.precision), "the new moderation model failed the gate");
            return Ok(Training::Rejected);
        }
        self.save(MODERATION_MODEL, candidate.to_bytes().map_err(|e| anyhow::anyhow!(e))?)?;
        self.set_moderation(candidate);
        Ok(Training::Accepted)
    }

    pub fn moderation_score(&self, vector: &[f32]) -> Option<(f32, f32, Band)> {
        let model = self.moderation_model()?;
        let logits = model.logits(vector);
        Some((classifier::sigmoid(logits.0), classifier::sigmoid(logits.1), model.band(logits)))
    }

    pub fn hide_threshold(&self) -> Option<f32> {
        self.moderation_model()?.meta.hide.map(classifier::sigmoid)
    }

    pub fn moderation_thresholds(&self) -> (Option<f32>, Option<f32>) {
        let Some(model) = self.moderation_model() else {
            return (None, None);
        };
        (model.meta.ban.map(classifier::sigmoid), model.meta.visible.map(classifier::sigmoid))
    }

    async fn score_moderation_all(&self) -> Result<(), InternalError> {
        let Some(model) = self.moderation_model() else {
            return Ok(());
        };
        for collection in [Collection::Stickers, Collection::Banned] {
            let names = self
                .edge
                .run(Default::default(), move |edge| edge.names(collection, Some(&SIGLIP2_SO400M)))
                .await?
                .into_iter()
                .collect_vec();
            for chunk in names.chunks(VECTOR_BATCH) {
                let vectors = self.named_vectors(collection, chunk.to_vec()).await?;
                let scores = vectors
                    .iter()
                    .map(|(file, vector)| {
                        let (ban, hide) = model.logits(vector);
                        (file.clone(), classifier::sigmoid(ban), classifier::sigmoid(hide))
                    })
                    .collect();
                self.database.set_moderation_scores(scores).await?;
            }
        }
        Ok(())
    }

    async fn train(&self, now: NaiveDateTime) -> Result<Training, InternalError> {
        let inputs = self.database.tag_inputs(None).await?;
        let mut vectors: HashMap<String, Vec<f32>> = HashMap::new();
        for chunk in inputs.chunks(VECTOR_BATCH) {
            let files = chunk.iter().map(|input| input.file.clone()).collect_vec();
            vectors.extend(
                self.edge
                    .run(vec![], move |edge| edge.vectors(Collection::Stickers, &SIGLIP2_SO400M, &files))
                    .await?,
            );
        }
        let (share, options, targets, current) =
            (self.config.held_out_set_share, self.config.training_options(), self.targets(), self.tag_model());
        let (candidate, current_maps, held_out, passing) = env::blocking(move || {
            let files = inputs
                .iter()
                .filter_map(|input| Some(TagFile { input, vector: vectors.get(&input.file)? }))
                .collect_vec();
            let held_out = files
                .iter()
                .filter(|file| is_held_out(file.input, share))
                .map(|file| TagFile { input: file.input, vector: file.vector })
                .collect_vec();
            let passing = files
                .iter()
                .filter(|file| file.input.direct >= targets.min_yes_tags)
                .count();
            let candidate = train_tag_model(&files, share, &options, targets, now);
            let current_maps = current.map(|model| model.evaluate(&held_out, targets));
            (candidate, current_maps, held_out.len(), passing)
        })
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        metrics::gauge!("fuzzle_tag_model_held_out_files").set(held_out as f64);
        metrics::gauge!("fuzzle_tag_model_files_with_negatives").set(passing as f64);
        let Some(candidate) = candidate else {
            return Ok(Training::NoData);
        };
        if let Some(current) = current_maps
            && (worse(candidate.meta.map_no_tags, current.map_no_tags)
                || worse(candidate.meta.map_full, current.map_full))
        {
            tracing::warn!(new = ?(candidate.meta.map_no_tags, candidate.meta.map_full), current = ?(current.map_no_tags, current.map_full), "the new tag model failed the gate");
            return Ok(Training::Rejected);
        }
        self.save(TAG_MODEL, candidate.to_bytes().map_err(|e| anyhow::anyhow!(e))?)?;
        self.set(Some(candidate));
        Ok(Training::Accepted)
    }

    pub async fn logits(
        &self,
        file: &StickerFileId,
    ) -> Result<Option<(Arc<TagModel>, TagInput, Vec<f32>)>, InternalError> {
        let Some(model) = self.tag_model() else { return Ok(None) };
        let files = vec![file.to_string()];
        let Some((_, vector)) = self
            .edge
            .run(vec![], {
                let files = files.clone();
                move |edge| edge.vectors(Collection::Stickers, &SIGLIP2_SO400M, &files)
            })
            .await?
            .pop()
        else {
            return Ok(None);
        };
        let Some(input) = self.database.tag_inputs(Some(files)).await?.pop() else {
            return Ok(None);
        };
        let logits = model.logits(&vector, &input.tags, &input.emojis);
        Ok(Some((model, input, logits)))
    }

    pub async fn suggestions(
        &self,
        file: &StickerFileId,
    ) -> Result<Option<(Vec<(String, f32)>, BTreeSet<String>)>, InternalError> {
        let Some((model, input, logits)) = self.logits(file).await? else {
            return Ok(None);
        };
        let top = model
            .meta
            .tags
            .iter()
            .zip(&logits)
            .filter(|(tag, _)| !input.tags.contains(*tag))
            .sorted_by(|a, b| b.1.total_cmp(a.1))
            .take(30);
        Ok(Some((
            top.map(|(tag, logit)| (tag.clone(), classifier::sigmoid(*logit)))
                .collect(),
            model.sure_no(&logits),
        )))
    }

    pub async fn rescore_all(&self) -> Result<(), InternalError> {
        let mut files = self
            .edge
            .run(Default::default(), |edge| edge.names(Collection::Stickers, Some(&SIGLIP2_SO400M)))
            .await?
            .into_iter()
            .collect_vec();
        files.extend(self.database.files_with_model_votes().await?);
        files.sort_unstable();
        files.dedup();
        for chunk in files.chunks(RESCORE_BATCH) {
            self.database.refresh_files(chunk.to_vec()).await?;
        }
        let (would_hide, would_publish) = self.database.model_vote_effects().await?;
        metrics::gauge!("fuzzle_tag_model_would_hide").set(would_hide as f64);
        metrics::gauge!("fuzzle_tag_model_would_publish").set(would_publish as f64);
        Ok(())
    }
}
