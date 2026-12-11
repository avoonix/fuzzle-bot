use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::NaiveDateTime;
use classifier::{
    FileError, Mlp, Options, Prior, Rng, Samples, average_precision, dot_rows, fit_scale_bias, precision_threshold,
    read_model, standardization, train, unit, write_model,
};
use serde::{Deserialize, Serialize};

use db::TagInput;

pub const LAYOUT: u32 = 2;
pub const PROMPTS: [&str; 4] = ["a sticker of a ", "", "a drawing of ", "furry art, "];
pub const MIN_FILES: usize = 20;
const PRIOR_FIT_FILES: usize = 5_000;
const NEAR_DUPLICATE: f32 = 0.93;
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
    pub absent_weight: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagModelMeta {
    pub layout: u32,
    pub tags: Vec<String>,
    pub emojis: Vec<String>,
    pub dimensions: usize,
    pub levels: Vec<Levels>,
    pub map_no_tags: Option<f64>,
    pub map_full: Option<f64>,
    pub trained_at: NaiveDateTime,
    pub prompts: Vec<String>,
    pub prior_scale: f32,
    pub prior_bias: f32,
    pub extra_samples: usize,
}

pub struct TagModel {
    pub mlp: Mlp,
    pub meta: TagModelMeta,
    pub prior: Prior,
    pub tag_index: HashMap<String, usize>,
    pub emoji_index: HashMap<String, usize>,
}

#[derive(Clone, Copy)]
pub struct TagFile<'a> {
    pub input: &'a TagInput,
    pub vector: &'a [f32],
    pub mean: &'a [f32],
}

pub struct ExtraSample {
    pub vector: Vec<f32>,
    pub tags: BTreeSet<String>,
}

pub struct Extras<'a> {
    pub samples: &'a [ExtraSample],
    pub known: &'a BTreeSet<String>,
    pub weight: f32,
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
    pub fn new(mlp: Mlp, meta: TagModelMeta, text: Vec<f32>) -> Self {
        let tag_index = meta.tags.iter().enumerate().map(|(i, tag)| (tag.clone(), i)).collect();
        let emoji_index = meta
            .emojis
            .iter()
            .enumerate()
            .map(|(i, emoji)| (emoji.clone(), i))
            .collect();
        let prior = Prior {
            dims: meta.dimensions,
            vectors: text,
            scale: meta.prior_scale,
            bias: meta.prior_bias,
        };
        Self { mlp, meta, prior, tag_index, emoji_index }
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FileError> {
        let (mlp, meta, text): (_, TagModelMeta, _) = read_model(bytes)?;
        if meta.layout != LAYOUT {
            return Err(FileError::Layout { found: meta.layout, expected: LAYOUT });
        }
        let expected = meta.tags.len() * meta.dimensions;
        if text.len() != expected {
            return Err(FileError::Size {
                found: text.len() * 4,
                expected: expected * 4,
            });
        }
        Ok(Self::new(mlp, meta, text))
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, FileError> {
        write_model(&self.mlp, &self.meta, &self.prior.vectors)
    }

    pub fn text_vectors(&self) -> HashMap<String, Vec<f32>> {
        if self.meta.prompts != PROMPTS {
            return HashMap::new();
        }
        let dims = self.meta.dimensions;
        self.meta
            .tags
            .iter()
            .zip(self.prior.vectors.chunks_exact(dims))
            .filter(|(_, vector)| vector.iter().any(|v| *v != 0.0))
            .map(|(tag, vector)| (tag.clone(), vector.to_vec()))
            .collect()
    }

    const fn shares_at(&self) -> usize {
        self.meta.dimensions + self.meta.tags.len() + self.meta.emojis.len()
    }

    const fn mean_at(&self) -> usize {
        self.shares_at() + self.meta.tags.len()
    }

    fn row(&self, file: &TagFile, context: bool) -> Vec<f32> {
        let dims = self.meta.dimensions;
        let mut x = vec![0.0; self.mean_at() + dims];
        x[..dims].copy_from_slice(&file.vector[..dims]);
        let mean_at = self.mean_at();
        x[mean_at..].copy_from_slice(&file.mean[..dims]);
        for i in file.input.emojis.iter().filter_map(|emoji| self.emoji_index.get(emoji)) {
            x[dims + self.meta.tags.len() + i] = 1.0;
        }
        if context {
            for i in file.input.tags.iter().filter_map(|tag| self.tag_index.get(tag)) {
                x[dims + i] = 1.0;
            }
            for (tag, share) in &file.input.shares {
                if let Some(i) = self.tag_index.get(tag) {
                    x[self.shares_at() + i] = *share;
                }
            }
        }
        x
    }

    fn with_prior(&self, vector: &[f32], mut logits: Vec<f32>) -> Vec<f32> {
        let dims = self.meta.dimensions;
        logits
            .iter_mut()
            .zip(self.prior.offsets(&vector[..dims], dims))
            .for_each(|(logit, offset)| *logit += offset);
        logits
    }

    pub fn logits(&self, file: &TagFile) -> Vec<f32> {
        let base = self.row(file, true);
        let visible: Vec<usize> = file
            .input
            .tags
            .iter()
            .filter_map(|tag| self.tag_index.get(tag).copied())
            .collect();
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
        self.with_prior(file.vector, logits)
    }

    pub fn logits_without_tags(&self, file: &TagFile) -> Vec<f32> {
        self.with_prior(file.vector, self.mlp.logits(&self.row(file, false)))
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
            let without = self.logits_without_tags(file);
            let with = self.logits(file);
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

struct Sample<'a> {
    vector: &'a [f32],
    mean: &'a [f32],
    tags: Vec<usize>,
    emojis: Vec<usize>,
    shares: Vec<(usize, f32)>,
    negatives: Vec<usize>,
    absent: f32,
    known: Option<&'a [f32]>,
}

impl Sample<'_> {
    fn labels(&self, y: &mut [f32], mask: &mut [f32]) {
        y.fill(0.0);
        match self.known {
            Some(known) => mask.copy_from_slice(known),
            None => {
                mask.fill(self.absent);
                self.negatives.iter().for_each(|&j| mask[j] = 1.0);
                self.tags.iter().for_each(|&j| mask[j] = 1.0);
            }
        }
        self.tags.iter().for_each(|&j| y[j] = 1.0);
    }
}

struct Training<'a> {
    samples: Vec<Sample<'a>>,
    dimensions: usize,
    shares_at: usize,
    mean_at: usize,
}

impl<'a> Training<'a> {
    fn new(model: &TagModel, files: &[&TagFile<'a>], absent_weight: f32, min_yes_tags: usize) -> Self {
        let index = |tags: &BTreeSet<String>| {
            tags.iter()
                .filter_map(|tag| model.tag_index.get(tag).copied())
                .collect()
        };
        let samples = files
            .iter()
            .map(|file| Sample {
                vector: file.vector,
                mean: file.mean,
                tags: index(&file.input.tags),
                emojis: file
                    .input
                    .emojis
                    .iter()
                    .filter_map(|emoji| model.emoji_index.get(emoji).copied())
                    .collect(),
                shares: file
                    .input
                    .shares
                    .iter()
                    .filter_map(|(tag, share)| Some((*model.tag_index.get(tag)?, *share)))
                    .collect(),
                negatives: index(&file.input.no),
                absent: if file.input.direct >= min_yes_tags {
                    1.0
                } else {
                    absent_weight
                },
                known: None,
            })
            .collect();
        Self {
            samples,
            dimensions: model.meta.dimensions,
            shares_at: model.shares_at(),
            mean_at: model.mean_at(),
        }
    }
}

impl Samples for Training<'_> {
    fn len(&self) -> usize {
        self.samples.len()
    }

    fn fill(&self, rows: &[usize], rng: &mut Rng, x: &mut [f32], y: &mut [f32], mask: &mut [f32]) {
        let (inputs, outputs, dims) = (x.len() / rows.len(), y.len() / rows.len(), self.dimensions);
        for (i, &row) in rows.iter().enumerate() {
            let sample = &self.samples[row];
            let (x, y, mask) = (
                &mut x[i * inputs..(i + 1) * inputs],
                &mut y[i * outputs..(i + 1) * outputs],
                &mut mask[i * outputs..(i + 1) * outputs],
            );
            x.fill(0.0);
            x[..dims].copy_from_slice(&sample.vector[..dims]);
            x[self.mean_at..].copy_from_slice(&sample.mean[..dims]);
            for &j in &sample.emojis {
                x[dims + outputs + j] = 1.0;
            }
            sample.labels(y, mask);
            let all_hidden = rng.uniform() < ALL_HIDDEN;
            if !all_hidden {
                for &(j, share) in &sample.shares {
                    x[self.shares_at + j] = share;
                }
            }
            let hide = rng.uniform();
            for &j in &sample.tags {
                if !all_hidden && rng.uniform() >= hide {
                    x[dims + j] = 1.0;
                    mask[j] = 0.0;
                }
            }
        }
    }
}

pub fn vocabulary<'a>(inputs: impl Iterator<Item = &'a TagInput>, held_out_share: f64) -> (Vec<String>, Vec<String>) {
    let (mut tags, mut emojis): (BTreeMap<&String, usize>, BTreeMap<&String, usize>) = Default::default();
    for input in inputs.filter(|input| !is_held_out(input, held_out_share)) {
        input.tags.iter().for_each(|tag| *tags.entry(tag).or_default() += 1);
        input
            .emojis
            .iter()
            .for_each(|emoji| *emojis.entry(emoji).or_default() += 1);
    }
    let frequent = |counts: BTreeMap<&String, usize>| {
        counts
            .into_iter()
            .filter(|(_, count)| *count >= MIN_FILES)
            .map(|(value, _)| value.clone())
            .collect()
    };
    (frequent(tags), frequent(emojis))
}

fn far_from<'a>(extras: &'a [ExtraSample], held_out: &[TagFile], dims: usize) -> Vec<&'a ExtraSample> {
    let units: Vec<f32> = extras.iter().flat_map(|extra| unit(&extra.vector[..dims])).collect();
    let mut nearest = vec![f32::NEG_INFINITY; extras.len()];
    for chunk in held_out.chunks(4_096) {
        let held: Vec<f32> = chunk.iter().flat_map(|file| unit(&file.vector[..dims])).collect();
        for (i, row) in dot_rows(&units, &held, dims).chunks_exact(chunk.len()).enumerate() {
            nearest[i] = row.iter().copied().fold(nearest[i], f32::max);
        }
    }
    extras
        .iter()
        .zip(nearest)
        .filter(|(_, cosine)| *cosine < NEAR_DUPLICATE)
        .map(|(extra, _)| extra)
        .collect()
}

fn fit_prior(training: &Training, text: &[f32], outputs: usize) -> (f32, f32) {
    let dims = training.dimensions;
    let prior = Prior {
        dims,
        vectors: text.to_vec(),
        scale: 1.0,
        bias: 0.0,
    };
    let with_vector: Vec<bool> = text.chunks_exact(dims).map(|v| v.iter().any(|x| *x != 0.0)).collect();
    let step = (training.samples.len() / PRIOR_FIT_FILES).max(1);
    let (mut cosines, mut labels, mut weights) = (vec![], vec![], vec![]);
    let (mut y, mut mask) = (vec![0.0; outputs], vec![0.0; outputs]);
    for sample in training.samples.iter().step_by(step) {
        sample.labels(&mut y, &mut mask);
        let row = prior.cosines(&sample.vector[..dims], dims);
        for j in (0..outputs).filter(|&j| with_vector[j] && mask[j] > 0.0) {
            cosines.push(row[j]);
            labels.push(y[j]);
            weights.push(mask[j]);
        }
    }
    fit_scale_bias(&cosines, &labels, &weights)
}

pub fn train_tag_model(
    files: &[TagFile],
    extras: &Extras,
    text: &HashMap<String, Vec<f32>>,
    held_out_share: f64,
    options: &Options,
    targets: Targets,
    trained_at: NaiveDateTime,
) -> Option<TagModel> {
    let dimensions = files.first()?.vector.len();
    let (held_out, training): (Vec<&TagFile>, Vec<&TagFile>) =
        files.iter().partition(|file| is_held_out(file.input, held_out_share));
    let held_out: Vec<TagFile> = held_out.into_iter().copied().collect();
    let (tags, emojis) = vocabulary(files.iter().map(|file| file.input), held_out_share);
    if tags.is_empty() {
        return None;
    }
    let (validation, fit): (Vec<&TagFile>, Vec<&TagFile>) =
        training.into_iter().partition(|file| is_validation(file.input));
    let fit_vectors: Vec<f32> = fit.iter().flat_map(|file| file.vector.iter().copied()).collect();
    let (image_shift, image_scale) = standardization(&fit_vectors, dimensions);
    let outputs = tags.len();
    let context = 2 * outputs + emojis.len();
    let mut shift = image_shift.clone();
    shift.extend(std::iter::repeat_n(0.0, context).chain(image_shift));
    let mut scale = image_scale.clone();
    scale.extend(std::iter::repeat_n(1.0, context).chain(image_scale));
    let text: Vec<f32> = tags
        .iter()
        .flat_map(|tag| text.get(tag).cloned().unwrap_or_else(|| vec![0.0; dimensions]))
        .collect();
    let meta = TagModelMeta {
        layout: LAYOUT,
        tags,
        emojis,
        dimensions,
        levels: vec![],
        map_no_tags: None,
        map_full: None,
        trained_at,
        prompts: PROMPTS.map(str::to_owned).to_vec(),
        prior_scale: 0.0,
        prior_bias: 0.0,
        extra_samples: 0,
    };
    let mut model = TagModel::new(Mlp::new(shift.clone(), scale.clone(), 0, outputs, &mut Rng::new(0)), meta, text);
    let mut fit = Training::new(&model, &fit, targets.absent_weight, targets.min_yes_tags);
    let validation = Training::new(&model, &validation, targets.absent_weight, targets.min_yes_tags);
    (model.prior.scale, model.prior.bias) = fit_prior(&fit, &model.prior.vectors, outputs);
    (model.meta.prior_scale, model.meta.prior_bias) = (model.prior.scale, model.prior.bias);
    let known: Vec<f32> = model
        .meta
        .tags
        .iter()
        .map(|tag| if extras.known.contains(tag) { extras.weight } else { 0.0 })
        .collect();
    let extra_samples = far_from(extras.samples, &held_out, dimensions);
    model.meta.extra_samples = extra_samples.len();
    fit.samples.extend(extra_samples.into_iter().map(|extra| {
        Sample {
            vector: &extra.vector,
            mean: &extra.vector,
            tags: extra
                .tags
                .iter()
                .filter_map(|tag| model.tag_index.get(tag).copied())
                .collect(),
            emojis: vec![],
            shares: vec![],
            negatives: vec![],
            absent: 0.0,
            known: Some(&known),
        }
    }));
    model.mlp = train(&fit, &validation, shift, scale, outputs, options, Some(&model.prior));
    drop(fit);
    let evaluation = model.evaluate(&held_out, targets);
    model.meta.levels = evaluation.levels;
    model.meta.map_no_tags = evaluation.map_no_tags;
    model.meta.map_full = evaluation.map_full;
    Some(model)
}

pub fn set_means<E>(
    inputs: &[TagInput],
    mut vectors: impl FnMut(&[String]) -> Result<Vec<(String, Vec<f32>)>, E>,
    batch: usize,
) -> Result<HashMap<BTreeSet<String>, Vec<f32>>, E> {
    let mut groups: BTreeMap<&BTreeSet<String>, BTreeSet<&String>> = BTreeMap::new();
    for input in inputs.iter().filter(|input| !input.sets.is_empty()) {
        groups
            .entry(&input.sets)
            .or_insert_with(|| input.mates.iter().chain([&input.file]).collect());
    }
    let mut means = HashMap::new();
    let mut pending: Vec<(&BTreeSet<String>, BTreeSet<&String>)> = vec![];
    let mut groups = groups.into_iter().peekable();
    while let Some(group) = groups.next() {
        pending.push(group);
        if pending.iter().map(|(_, files)| files.len()).sum::<usize>() < batch && groups.peek().is_some() {
            continue;
        }
        let names: Vec<String> = pending
            .iter()
            .flat_map(|(_, files)| files.iter().map(|file| (*file).clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let found: HashMap<String, Vec<f32>> = vectors(&names)?.into_iter().collect();
        for (sets, files) in std::mem::take(&mut pending) {
            let mut sum: Vec<f32> = vec![];
            let mut count = 0.0;
            for vector in files.iter().filter_map(|file| found.get(*file)) {
                sum.resize(vector.len(), 0.0);
                sum.iter_mut().zip(vector).for_each(|(s, v)| *s += v);
                count += 1.0;
            }
            if count > 0.0 {
                sum.iter_mut().for_each(|s| *s /= count);
                means.insert(sets.clone(), sum);
            }
        }
    }
    Ok(means)
}
