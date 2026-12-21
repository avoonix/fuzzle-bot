use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Instant;

use crate::Config;
use crate::bot::InternalError;
use crate::classifiers::moderation::{
    self, Band, ModerationFile, ModerationModel, ModerationTargets, train_moderation_model,
};
use crate::classifiers::tag_model::{
    ExtraSample, Extras, PROMPTS, TagFile, TagModel, Targets, is_held_out, set_means, train_tag_model, vocabulary,
};
use crate::classifiers::trust::{self, Trust};
use crate::classifiers::worse;
use chrono::{NaiveDate, NaiveDateTime, Timelike};
use db::Label;
use db::StickerFileId;
use db::{Database, TagInput};
use env::{Clock, Env};
use itertools::Itertools;
use search::inference::Inference;
use search::{Collection, Edge, EdgeError, EdgeIndex, models::SIGLIP2_SO400M};
use serde::Deserialize;

const LIVE_SAMPLE: i64 = 5_000;
const RESCORE_BATCH: usize = 100;
const VECTOR_BATCH: usize = 1_000;
const TAG_MODEL: &str = "tag_model";
const MODERATION_MODEL: &str = "moderation_model";
const EXTRA_SAMPLES: &str = "tag_model_extra_samples";
const TEXT_BATCH: usize = 64;
const LOWEST_USERS: usize = 20;
const LOWEST_MIN_VOTES: usize = 20;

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
    inference: Inference<E>,
    config: Arc<Config>,
    tag: Shared,
    moderation: Shared<ModerationModel>,
    trained_on: Arc<Mutex<Option<NaiveDate>>>,
    retrain: Arc<Mutex<RetrainStatus>>,
    reported_users: Arc<Mutex<BTreeSet<i64>>>,
}

#[derive(Clone)]
struct Scorer {
    edge: EdgeIndex,
    tag: Shared,
}

impl Scorer {
    fn votes(&self, inputs: &[TagInput]) -> Vec<BTreeMap<String, i64>> {
        let Some(model) = self.tag.read().unwrap_or_else(PoisonError::into_inner).clone() else {
            return vec![BTreeMap::new(); inputs.len()];
        };
        let context = self
            .edge
            .blocking(Context::default(), |edge| Context::load(edge, inputs))
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "no vectors for scoring");
                Context::default()
            });
        inputs
            .iter()
            .map(|input| {
                context
                    .file(input)
                    .map_or_else(BTreeMap::new, |file| model.votes(&model.logits(&file), &input.yes))
            })
            .collect()
    }
}

#[derive(Default)]
struct Context {
    vectors: HashMap<String, Vec<f32>>,
    means: HashMap<BTreeSet<String>, Vec<f32>>,
}

impl Context {
    fn load(edge: &Edge, inputs: &[TagInput]) -> Result<Self, EdgeError> {
        let vectors = |names: &[String]| edge.vectors(Collection::Stickers, &SIGLIP2_SO400M, names);
        let mut own = HashMap::new();
        for chunk in inputs.chunks(VECTOR_BATCH) {
            own.extend(vectors(&chunk.iter().map(|input| input.file.clone()).collect_vec())?);
        }
        Ok(Self {
            vectors: own,
            means: set_means(inputs, vectors, VECTOR_BATCH)?,
        })
    }

    fn file<'a>(&'a self, input: &'a TagInput) -> Option<TagFile<'a>> {
        let vector = self.vectors.get(&input.file)?;
        Some(TagFile {
            input,
            vector,
            mean: self.means.get(&input.sets).unwrap_or(vector),
        })
    }
}

#[derive(Deserialize)]
struct ExtraHeader {
    model: String,
    dimensions: usize,
    tags: Vec<Vec<String>>,
}

/// a JSON header with the model, the dimensions and each row's tag names, then the vectors as little-endian `f32`
fn parse_extra_samples(bytes: &[u8]) -> Result<Vec<ExtraSample>, String> {
    let split = bytes.iter().position(|&b| b == b'\n').ok_or("no header line")?;
    let header: ExtraHeader = serde_json::from_slice(&bytes[..split]).map_err(|e| e.to_string())?;
    if (header.model.as_str(), header.dimensions) != (SIGLIP2_SO400M.id, SIGLIP2_SO400M.dimensions) {
        return Err(format!("vectors of {} with {} dimensions", header.model, header.dimensions));
    }
    let floats: Vec<f32> = bytes[split + 1..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    if floats.len() != header.tags.len() * header.dimensions {
        return Err(format!("{} floats for {} rows", floats.len(), header.tags.len()));
    }
    Ok(header
        .tags
        .into_iter()
        .zip(floats.chunks_exact(header.dimensions))
        .map(|(tags, vector)| ExtraSample {
            vector: vector.to_vec(),
            tags: tags.into_iter().collect(),
        })
        .collect())
}

impl<E: Env> ModelService<E> {
    pub fn new(env: E, database: Database, edge: EdgeIndex, inference: Inference<E>, config: Arc<Config>) -> Self {
        let service = Self {
            env,
            database,
            edge,
            inference,
            config,
            tag: Shared::default(),
            moderation: Shared::default(),
            trained_on: Arc::default(),
            reported_users: Arc::default(),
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

    pub fn set_moderation(&self, model: ModerationModel) {
        for (name, value) in [
            ("auc", model.meta.auc),
            ("precision", model.meta.precision),
            ("hide_auc", model.meta.hide_auc),
            ("hide_precision", model.meta.hide_precision),
        ] {
            metrics::gauge!("fuzzle_moderation_model", "metric" => name).set(value.unwrap_or(f64::NAN));
        }
        for (name, logit) in [
            ("ban", model.meta.ban),
            ("visible", model.meta.visible),
            ("hide", model.meta.hide),
        ] {
            metrics::gauge!("fuzzle_moderation_threshold", "threshold" => name)
                .set(logit.map_or(f64::NAN, |l| f64::from(classifier::sigmoid(l))));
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
            metrics::gauge!("fuzzle_tag_model_extra_samples").set(model.meta.extra_samples as f64);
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
            absent_weight: self.config.tag_soft_negative_weight,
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
        let sample = self
            .named_vectors(Collection::Stickers, self.database.live_file_sample(LIVE_SAMPLE).await?)
            .await?;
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
            for (name, label) in [("bad", Label::Bad), ("good", Label::Good), ("hide", Label::Hide)] {
                metrics::gauge!("fuzzle_moderation_held_out_files", "label" => name)
                    .set(held_out.iter().filter(|file| file.label == label).count() as f64);
            }
            let targets = ModerationTargets {
                ban_precision: config.ban_precision,
                visible_recall: config.visible_ban_recall,
                hide_precision: config.hide_precision,
            };
            let live = sample.values().map(Vec::as_slice).collect_vec();
            let live_rule = config.moderation_live_share;
            let current = current.map(|model| model.evaluate(&held_out, targets, live_rule.then_some(&live[..])));
            let candidate = train_moderation_model(
                &files,
                config.held_out_set_share,
                &config.training_options(),
                targets,
                &live,
                live_rule,
                now,
            );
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

    /// ban, visible and hide of the rule that doesn't act, as probabilities
    pub fn shadow_thresholds(&self) -> [Option<f32>; 3] {
        let shadow = self.moderation_model().and_then(|model| model.meta.shadow);
        [
            shadow.and_then(|s| s.ban),
            shadow.and_then(|s| s.visible),
            shadow.and_then(|s| s.hide),
        ]
        .map(|t| t.map(classifier::sigmoid))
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
        let inputs: Arc<[TagInput]> = self.database.tag_inputs(None).await?.into();
        let context = Arc::new({
            let inputs = inputs.clone();
            self.edge
                .run(Context::default(), move |edge| Context::load(edge, &inputs))
                .await?
        });
        let training = self.train_on(inputs.clone(), context.clone(), now).await?;
        self.update_trust(inputs, context).await?;
        Ok(training)
    }

    async fn update_trust(&self, inputs: Arc<[TagInput]>, context: Arc<Context>) -> Result<(), InternalError> {
        let votes = self.database.human_votes().await?;
        let (model, share) = (self.tag_model(), self.config.held_out_set_share);
        let trust = env::blocking(move || {
            let mut probabilities = HashMap::new();
            for (model, input) in model
                .iter()
                .flat_map(|model| inputs.iter().map(move |input| (model, input)))
            {
                let Some(file) = context.file(input).filter(|_| is_held_out(input, share)) else {
                    continue;
                };
                for (tag, logit) in model.meta.tags.iter().zip(model.logits(&file)) {
                    if input.yes.contains(tag) || input.tags.contains(tag) || input.no.contains(tag) {
                        probabilities.insert((input.file.clone(), tag.clone()), f64::from(classifier::sigmoid(logit)));
                    }
                }
            }
            trust::compute(&votes, &probabilities)
        })
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        self.report_trust(&trust);
        let users = trust
            .users
            .iter()
            .map(|(user, t)| (*user, t.reliability, i64::try_from(t.checked_votes).unwrap_or(i64::MAX), t.weight))
            .collect();
        let reweighted = self.database.set_user_trust(users).await?;
        if self.config.user_trust_weighting {
            for chunk in reweighted.chunks(RESCORE_BATCH) {
                self.rescore(chunk.to_vec()).await?;
            }
        }
        Ok(())
    }

    fn report_trust(&self, trust: &Trust) {
        metrics::gauge!("fuzzle_user_trust_neutral").set(trust.neutral);
        for (label, count) in [
            ("full", trust.users.values().filter(|t| t.weight >= 1.0).count()),
            (
                "partial",
                trust
                    .users
                    .values()
                    .filter(|t| t.weight > 0.0 && t.weight < 1.0)
                    .count(),
            ),
            ("zero", trust.users.values().filter(|t| t.weight <= 0.0).count()),
        ] {
            metrics::gauge!("fuzzle_user_trust_users", "weight" => label).set(count as f64);
        }
        let lowest: BTreeSet<i64> = trust
            .users
            .iter()
            .filter(|(_, t)| t.checked_votes >= LOWEST_MIN_VOTES)
            .sorted_by(|a, b| a.1.reliability.total_cmp(&b.1.reliability))
            .take(LOWEST_USERS)
            .map(|(user, _)| *user)
            .collect();
        let mut reported = self.reported_users.lock().unwrap_or_else(PoisonError::into_inner);
        for user in reported.difference(&lowest) {
            metrics::gauge!("fuzzle_user_reliability", "user" => user.to_string()).set(f64::NAN);
        }
        for user in &lowest {
            metrics::gauge!("fuzzle_user_reliability", "user" => user.to_string()).set(trust.users[user].reliability);
        }
        *reported = lowest;
    }

    async fn train_on(
        &self,
        inputs: Arc<[TagInput]>,
        context: Arc<Context>,
        now: NaiveDateTime,
    ) -> Result<Training, InternalError> {
        let share = self.config.held_out_set_share;
        let (tags, _) = vocabulary(inputs.iter().filter(|input| context.vectors.contains_key(&input.file)), share);
        let text = self.text_vectors(&tags).await;
        let (extras, known) = self.extra_samples(tags).await?;
        let (options, targets, current, weight) =
            (self.config.training_options(), self.targets(), self.tag_model(), self.config.tag_extra_sample_weight);
        let (candidate, current_maps, held_out, passing) = env::blocking(move || {
            let files = inputs.iter().filter_map(|input| context.file(input)).collect_vec();
            let held_out = files
                .iter()
                .filter(|file| is_held_out(file.input, share))
                .copied()
                .collect_vec();
            let passing = files
                .iter()
                .filter(|file| file.input.direct >= targets.min_yes_tags)
                .count();
            let extras = Extras { samples: &extras, known: &known, weight };
            let candidate = train_tag_model(&files, &extras, &text, share, &options, targets, now);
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

    async fn text_vectors(&self, tags: &[String]) -> HashMap<String, Vec<f32>> {
        let mut text = self.tag_model().map(|model| model.text_vectors()).unwrap_or_default();
        let missing = tags
            .iter()
            .filter(|tag| !text.contains_key(*tag))
            .cloned()
            .collect_vec();
        for chunk in missing.chunks(TEXT_BATCH) {
            let prompts = chunk
                .iter()
                .flat_map(|tag| PROMPTS.map(|prefix| format!("{prefix}{}", tag.replace('_', " "))))
                .collect_vec();
            match self.inference.texts(&SIGLIP2_SO400M, &prompts).await {
                Ok(vectors) => {
                    for (tag, vectors) in chunk.iter().zip(vectors.as_chunks::<{ PROMPTS.len() }>().0) {
                        let mut sum = vec![0.0; SIGLIP2_SO400M.dimensions];
                        for vector in vectors {
                            sum.iter_mut().zip(classifier::unit(vector)).for_each(|(s, v)| *s += v);
                        }
                        text.insert(tag.clone(), classifier::unit(&sum));
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, missing = missing.len(), "tags without a text vector get the prior's bias alone");
                    break;
                }
            }
        }
        text
    }

    async fn extra_samples(
        &self,
        vocabulary: Vec<String>,
    ) -> Result<(Vec<ExtraSample>, BTreeSet<String>), InternalError> {
        let Some(bytes) = self.read(EXTRA_SAMPLES) else {
            return Ok(Default::default());
        };
        let mut samples = match parse_extra_samples(&bytes) {
            Ok(samples) => samples,
            Err(error) => {
                tracing::error!(%error, "the extra samples file can't be read");
                return Ok(Default::default());
            }
        };
        let names = samples
            .iter()
            .flat_map(|sample| sample.tags.iter().cloned())
            .unique()
            .collect();
        let (aliases, known) = self.database.e621_tags(names, vocabulary).await?;
        for sample in &mut samples {
            sample.tags = sample
                .tags
                .iter()
                .map(|tag| aliases.get(tag).unwrap_or(tag).clone())
                .collect();
        }
        Ok((samples, known))
    }

    pub async fn logits(
        &self,
        file: &StickerFileId,
    ) -> Result<Option<(Arc<TagModel>, TagInput, Vec<f32>)>, InternalError> {
        let Some(model) = self.tag_model() else { return Ok(None) };
        let Some(input) = self.database.tag_inputs(Some(vec![file.to_string()])).await?.pop() else {
            return Ok(None);
        };
        let inputs = vec![input];
        let (inputs, logits) = self
            .edge
            .run((vec![], None), {
                let model = model.clone();
                move |edge| {
                    let context = Context::load(edge, &inputs)?;
                    let logits = context.file(&inputs[0]).map(|file| model.logits(&file));
                    Ok((inputs, logits))
                }
            })
            .await?;
        Ok(logits
            .zip(inputs.into_iter().next())
            .map(|(logits, input)| (model, input, logits)))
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
        let with_vector = self
            .edge
            .run(Default::default(), |edge| edge.names(Collection::Stickers, Some(&SIGLIP2_SO400M)))
            .await?;
        let mut files = self
            .database
            .files_by_set()
            .await?
            .into_iter()
            .filter(|file| with_vector.contains(file))
            .collect_vec();
        let listed: std::collections::HashSet<String> = files.iter().cloned().collect();
        files.extend(
            self.database
                .files_with_model_votes()
                .await?
                .into_iter()
                .filter(|file| !listed.contains(file)),
        );
        for chunk in files.chunks(RESCORE_BATCH) {
            self.rescore(chunk.to_vec()).await?;
        }
        let (would_hide, would_publish) = self.database.model_vote_effects().await?;
        metrics::gauge!("fuzzle_tag_model_would_hide").set(would_hide as f64);
        metrics::gauge!("fuzzle_tag_model_would_publish").set(would_publish as f64);
        Ok(())
    }
}

impl<E: Env> ModelService<E> {
    fn scorer(&self) -> Scorer {
        Scorer {
            edge: self.edge.clone(),
            tag: self.tag.clone(),
        }
    }

    pub fn fresh_votes(&self, inputs: &[TagInput]) -> Vec<BTreeMap<String, i64>> {
        self.scorer().votes(inputs)
    }

    pub async fn rescore(&self, files: Vec<String>) -> Result<(), InternalError> {
        let inputs = self.database.tag_inputs(Some(files.clone())).await?;
        let scorer = self.scorer();
        let mut scored: BTreeMap<String, BTreeMap<String, i64>> = env::blocking(move || {
            let votes = scorer.votes(&inputs);
            inputs.into_iter().map(|input| input.file).zip(votes).collect()
        })
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        let votes = files
            .into_iter()
            .map(|file| {
                let votes = scored.remove(&file).unwrap_or_default();
                (file, votes)
            })
            .collect();
        Ok(self.database.store_model_votes(votes).await?)
    }
}
