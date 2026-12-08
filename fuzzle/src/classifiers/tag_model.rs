use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::NaiveDateTime;
use classifier::{
    FileError, Mlp, Options, Rng, Samples, average_precision, precision_threshold, read_model, standardization, train,
    write_model,
};
use serde::{Deserialize, Serialize};

use crate::database::TagInput;

pub const MIN_FILES: usize = 20;
pub const MIN_HELD_OUT_POSITIVES: usize = 20;
const ALL_HIDDEN: f32 = 0.25;
const VALIDATION_SHARE: f64 = 0.15;
pub const SURE_YES_TARGETS: [f64; 5] = [0.90, 0.93, 0.95, 0.97, 0.99];
pub const LIKELY_YES_TARGETS: [f64; 5] = [0.60, 0.65, 0.70, 0.75, 0.80];

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Levels {
    pub sure_yes: Option<f32>,
    pub likely_yes: Option<f32>,
    pub sure_no: Option<f32>,
    pub average_precision: Option<f64>,
    #[serde(default)]
    pub sure_yes_what_if: [Option<f32>; 5],
    #[serde(default)]
    pub likely_yes_what_if: [Option<f32>; 5],
}

#[derive(Debug, Clone, Copy)]
pub struct Targets {
    pub sure_yes: f64,
    pub likely_yes: f64,
    pub sure_no: f64,
    pub min_yes_tags: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagModelMeta {
    pub tags: Vec<String>,
    pub emojis: Vec<String>,
    pub dimensions: usize,
    pub levels: Vec<Levels>,
    pub map_no_tags: Option<f64>,
    pub map_full: Option<f64>,
    pub trained_at: NaiveDateTime,
}

pub struct TagModel {
    pub mlp: Mlp,
    pub meta: TagModelMeta,
    pub tag_index: HashMap<String, usize>,
    pub emoji_index: HashMap<String, usize>,
}

pub struct TagFile<'a> {
    pub input: &'a TagInput,
    pub vector: &'a [f32],
}

#[derive(Debug, Clone, Default)]
pub struct Evaluation {
    pub map_no_tags: Option<f64>,
    pub map_full: Option<f64>,
    pub levels: Vec<Levels>,
}

pub fn bucket(set: &str, salt: &str) -> f64 {
    let hash = format!("{salt}:{set}")
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    (hash % 10_000) as f64 / 10_000.0
}

pub fn is_held_out(input: &TagInput, share: f64) -> bool {
    !input.sets.is_empty() && input.sets.iter().all(|set| bucket(set, "held-out") < share)
}

fn is_validation(input: &TagInput) -> bool {
    !input.sets.is_empty()
        && input
            .sets
            .iter()
            .all(|set| bucket(set, "validation") < VALIDATION_SHARE)
}

impl TagModel {
    pub fn new(mlp: Mlp, meta: TagModelMeta) -> Self {
        let tag_index = meta.tags.iter().enumerate().map(|(i, tag)| (tag.clone(), i)).collect();
        let emoji_index = meta
            .emojis
            .iter()
            .enumerate()
            .map(|(i, emoji)| (emoji.clone(), i))
            .collect();
        Self { mlp, meta, tag_index, emoji_index }
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FileError> {
        let (mlp, meta) = read_model(bytes)?;
        Ok(Self::new(mlp, meta))
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, FileError> {
        write_model(&self.mlp, &self.meta)
    }

    fn row<'a>(
        &self,
        vector: &[f32],
        tags: impl IntoIterator<Item = &'a String>,
        emojis: &BTreeSet<String>,
    ) -> Vec<f32> {
        let (dims, tag_count) = (self.meta.dimensions, self.meta.tags.len());
        let mut x = vec![0.0; dims + tag_count + self.meta.emojis.len()];
        x[..dims].copy_from_slice(&vector[..dims]);
        for i in tags.into_iter().filter_map(|tag| self.tag_index.get(tag)) {
            x[dims + i] = 1.0;
        }
        for i in emojis.iter().filter_map(|emoji| self.emoji_index.get(emoji)) {
            x[dims + tag_count + i] = 1.0;
        }
        x
    }

    pub fn logits(&self, vector: &[f32], tags: &BTreeSet<String>, emojis: &BTreeSet<String>) -> Vec<f32> {
        let base = self.row(vector, tags, emojis);
        let visible: Vec<usize> = tags.iter().filter_map(|tag| self.tag_index.get(tag).copied()).collect();
        let mut x = base.clone();
        for &j in &visible {
            let start = x.len();
            x.extend_from_slice(&base);
            x[start + self.meta.dimensions + j] = 0.0;
        }
        let out = self.mlp.logits(&x);
        let n = self.meta.tags.len();
        let mut logits = out[..n].to_vec();
        for (k, &j) in visible.iter().enumerate() {
            logits[j] = out[(k + 1) * n + j];
        }
        logits
    }

    pub fn logits_without_tags(&self, vector: &[f32], emojis: &BTreeSet<String>) -> Vec<f32> {
        self.mlp.logits(&self.row(vector, [], emojis))
    }

    pub fn votes(&self, logits: &[f32], yes: &BTreeSet<String>) -> BTreeMap<String, i64> {
        let mut votes = BTreeMap::new();
        for ((tag, levels), &logit) in self.meta.tags.iter().zip(&self.meta.levels).zip(logits) {
            let vote = if levels.sure_yes.is_some_and(|t| logit >= t) {
                2
            } else if levels.likely_yes.is_some_and(|t| logit >= t) {
                1
            } else if levels.sure_no.is_some_and(|t| logit <= t) && yes.contains(tag) {
                -1
            } else {
                continue;
            };
            votes.insert(tag.clone(), vote);
        }
        votes
    }

    pub fn sure_no(&self, logits: &[f32]) -> BTreeSet<String> {
        self.meta
            .tags
            .iter()
            .zip(&self.meta.levels)
            .zip(logits)
            .filter(|((_, levels), logit)| levels.sure_no.is_some_and(|t| **logit <= t))
            .map(|((tag, _), _)| tag.clone())
            .collect()
    }

    pub fn evaluate(&self, held_out: &[TagFile], targets: Targets) -> Evaluation {
        let n = self.meta.tags.len();
        let (mut none, mut full, mut labels, mut skip) =
            (vec![vec![]; n], vec![vec![]; n], vec![vec![]; n], vec![vec![]; n]);
        for file in held_out {
            let without = self.logits_without_tags(file.vector, &file.input.emojis);
            let with = self.logits(file.vector, &file.input.tags, &file.input.emojis);
            for (j, tag) in self.meta.tags.iter().enumerate() {
                let Some(label) = label(file.input, tag, targets.min_yes_tags) else {
                    continue;
                };
                none[j].push(without[j]);
                full[j].push(with[j]);
                labels[j].push(label);
                skip[j].push(file.input.implied.contains(tag));
            }
        }
        let (mut aps_none, mut aps_full, mut levels) = (vec![], vec![], vec![Levels::default(); n]);
        for j in 0..n {
            if labels[j].iter().filter(|&&l| l).count() < MIN_HELD_OUT_POSITIVES {
                continue;
            }
            let kept = |values: &[f32]| {
                values
                    .iter()
                    .zip(&skip[j])
                    .filter(|(_, s)| !**s)
                    .map(|(v, _)| *v)
                    .collect::<Vec<_>>()
            };
            let full_labels: Vec<bool> = labels[j]
                .iter()
                .zip(&skip[j])
                .filter(|(_, s)| !**s)
                .map(|(l, _)| *l)
                .collect();
            let full_scores = kept(&full[j]);
            let ap = average_precision(&none[j], &labels[j]);
            aps_none.extend(ap);
            aps_full.extend(average_precision(&full_scores, &full_labels));
            let stricter = |target: f64| {
                Some(precision_threshold(&none[j], &labels[j], target)?.max(precision_threshold(
                    &full_scores,
                    &full_labels,
                    target,
                )?))
            };
            let negated = |scores: &[f32], labels: &[bool], target: f64| {
                let scores: Vec<f32> = scores.iter().map(|s| -s).collect();
                let labels: Vec<bool> = labels.iter().map(|l| !l).collect();
                precision_threshold(&scores, &labels, target).map(|t| -t)
            };
            levels[j] = Levels {
                sure_yes: stricter(targets.sure_yes),
                likely_yes: stricter(targets.likely_yes),
                sure_no: negated(&none[j], &labels[j], targets.sure_no)
                    .zip(negated(&full_scores, &full_labels, targets.sure_no))
                    .map(|(a, b)| a.min(b)),
                average_precision: ap,
                sure_yes_what_if: SURE_YES_TARGETS.map(stricter),
                likely_yes_what_if: LIKELY_YES_TARGETS.map(stricter),
            };
        }
        let mean = |aps: &[f64]| (!aps.is_empty()).then(|| 100.0 * aps.iter().sum::<f64>() / aps.len() as f64);
        Evaluation {
            map_no_tags: mean(&aps_none),
            map_full: mean(&aps_full),
            levels,
        }
    }
}

fn label(input: &TagInput, tag: &String, min_yes_tags: usize) -> Option<bool> {
    if input.tags.contains(tag) {
        Some(true)
    } else if input.no.contains(tag) || input.direct >= min_yes_tags {
        Some(false)
    } else {
        None
    }
}

struct Prepared {
    row: Vec<f32>,
    tags: Vec<usize>,
    labels: Vec<f32>,
    known: Vec<f32>,
}

struct Training {
    files: Vec<Prepared>,
    dimensions: usize,
}

impl Training {
    fn new(model: &TagModel, files: &[&TagFile], min_yes_tags: usize) -> Self {
        let files = files
            .iter()
            .map(|file| {
                let labels = model
                    .meta
                    .tags
                    .iter()
                    .map(|tag| label(file.input, tag, min_yes_tags))
                    .collect::<Vec<_>>();
                Prepared {
                    row: model.row(file.vector, [], &file.input.emojis),
                    tags: file
                        .input
                        .tags
                        .iter()
                        .filter_map(|tag| model.tag_index.get(tag).copied())
                        .collect(),
                    known: labels.iter().map(|label| f32::from(label.is_some())).collect(),
                    labels: labels.iter().map(|label| f32::from(*label == Some(true))).collect(),
                }
            })
            .collect();
        Self { files, dimensions: model.meta.dimensions }
    }
}

impl Samples for Training {
    fn len(&self) -> usize {
        self.files.len()
    }

    fn fill(&self, rows: &[usize], rng: &mut Rng, x: &mut [f32], y: &mut [f32], mask: &mut [f32]) {
        for (i, &row) in rows.iter().enumerate() {
            let file = &self.files[row];
            let (inputs, outputs) = (file.row.len(), file.labels.len());
            let (x, y, mask) = (
                &mut x[i * inputs..(i + 1) * inputs],
                &mut y[i * outputs..(i + 1) * outputs],
                &mut mask[i * outputs..(i + 1) * outputs],
            );
            x.copy_from_slice(&file.row);
            y.copy_from_slice(&file.labels);
            mask.copy_from_slice(&file.known);
            let all_hidden = rng.uniform() < ALL_HIDDEN;
            let hide = rng.uniform();
            for &j in &file.tags {
                if !all_hidden && rng.uniform() >= hide {
                    x[self.dimensions + j] = 1.0;
                    mask[j] = 0.0;
                }
            }
        }
    }
}

pub fn train_tag_model(
    files: &[TagFile],
    held_out_share: f64,
    options: &Options,
    targets: Targets,
    trained_at: NaiveDateTime,
) -> Option<TagModel> {
    let dimensions = files.first()?.vector.len();
    let (held_out, training): (Vec<&TagFile>, Vec<&TagFile>) =
        files.iter().partition(|file| is_held_out(file.input, held_out_share));
    let frequent = |values: &mut dyn Iterator<Item = &String>| {
        let mut counts: BTreeMap<&String, usize> = BTreeMap::new();
        values.for_each(|value| *counts.entry(value).or_default() += 1);
        counts
            .into_iter()
            .filter(|(_, count)| *count >= MIN_FILES)
            .map(|(value, _)| value.clone())
            .collect::<Vec<_>>()
    };
    let tags = frequent(&mut training.iter().flat_map(|file| &file.input.tags));
    let emojis = frequent(&mut training.iter().flat_map(|file| &file.input.emojis));
    if tags.is_empty() {
        return None;
    }
    let (validation, fit): (Vec<&TagFile>, Vec<&TagFile>) =
        training.into_iter().partition(|file| is_validation(file.input));
    let fit_vectors: Vec<f32> = fit.iter().flat_map(|file| file.vector.iter().copied()).collect();
    let (mut shift, mut scale) = standardization(&fit_vectors, dimensions);
    shift.resize(dimensions + tags.len() + emojis.len(), 0.0);
    scale.resize(dimensions + tags.len() + emojis.len(), 1.0);
    let outputs = tags.len();
    let meta = TagModelMeta {
        tags,
        emojis,
        dimensions,
        levels: vec![],
        map_no_tags: None,
        map_full: None,
        trained_at,
    };
    let placeholder = TagModel::new(Mlp::new(shift.clone(), scale.clone(), 0, outputs, &mut Rng::new(0)), meta);
    let fit = Training::new(&placeholder, &fit, targets.min_yes_tags);
    let validation = Training::new(&placeholder, &validation, targets.min_yes_tags);
    let mlp = train(&fit, &validation, shift, scale, outputs, options);
    let mut model = TagModel::new(mlp, placeholder.meta);
    let held_out: Vec<TagFile> = held_out
        .into_iter()
        .map(|file| TagFile { input: file.input, vector: file.vector })
        .collect();
    let evaluation = model.evaluate(&held_out, targets);
    model.meta.levels = evaluation.levels;
    model.meta.map_no_tags = evaluation.map_no_tags;
    model.meta.map_full = evaluation.map_full;
    Some(model)
}
