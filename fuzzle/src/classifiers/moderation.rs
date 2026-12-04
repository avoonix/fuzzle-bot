use std::collections::BTreeSet;

use chrono::NaiveDateTime;
use classifier::{FileError, Mlp, Options, Rng, Samples, precision_threshold, read_model, roc_auc, standardization, train, write_model};
use serde::{Deserialize, Serialize};

use super::tag_model::bucket;

const VALIDATION_SHARE: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Band {
    Visible,
    Uncertain,
    Sure,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModerationMeta {
    pub dimensions: usize,
    pub ban: Option<f32>,
    pub visible: Option<f32>,
    pub auc: Option<f64>,
    pub precision: Option<f64>,
    pub trained_at: NaiveDateTime,
}

pub struct ModerationModel {
    pub mlp: Mlp,
    pub meta: ModerationMeta,
}

pub struct ModerationFile<'a> {
    pub sets: &'a BTreeSet<String>,
    pub vector: &'a [f32],
    pub bad: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ModerationEvaluation {
    pub auc: Option<f64>,
    pub precision: Option<f64>,
    pub ban: Option<f32>,
    pub visible: Option<f32>,
}

fn held_out(sets: &BTreeSet<String>, share: f64, salt: &str) -> bool {
    !sets.is_empty() && sets.iter().all(|set| bucket(set, salt) < share)
}

impl ModerationModel {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FileError> {
        let (mlp, meta) = read_model(bytes)?;
        Ok(Self { mlp, meta })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, FileError> {
        write_model(&self.mlp, &self.meta)
    }

    pub fn logit(&self, vector: &[f32]) -> f32 {
        self.mlp.logits(&vector[..self.meta.dimensions])[0]
    }

    pub fn band(&self, logit: f32) -> Band {
        if self.meta.ban.is_some_and(|t| logit >= t) {
            Band::Sure
        } else if self.meta.visible.is_some_and(|t| logit >= t) {
            Band::Uncertain
        } else {
            Band::Visible
        }
    }

    pub fn evaluate(&self, held_out: &[&ModerationFile], ban_precision: f64, visible_recall: f64) -> ModerationEvaluation {
        let scores: Vec<f32> = held_out.iter().map(|file| self.logit(file.vector)).collect();
        let labels: Vec<bool> = held_out.iter().map(|file| file.bad).collect();
        let ban = precision_threshold(&scores, &labels, ban_precision);
        let mut bans: Vec<f32> = scores.iter().zip(&labels).filter(|(_, bad)| **bad).map(|(s, _)| *s).collect();
        bans.sort_by(f32::total_cmp);
        let visible = (!bans.is_empty()).then(|| bans[((1.0 - visible_recall) * bans.len() as f64) as usize]);
        let precision = ban.map(|t| {
            let banned: Vec<bool> = scores.iter().zip(&labels).filter(|(s, _)| **s >= t).map(|(_, bad)| *bad).collect();
            100.0 * banned.iter().filter(|&&bad| bad).count() as f64 / banned.len() as f64
        });
        ModerationEvaluation { auc: roc_auc(&scores, &labels).map(|auc| 100.0 * auc), precision, ban, visible: visible.map(|v| ban.map_or(v, |b| v.min(b))) }
    }
}

struct Training<'a> {
    files: Vec<&'a ModerationFile<'a>>,
}

impl Samples for Training<'_> {
    fn len(&self) -> usize {
        self.files.len()
    }

    fn fill(&self, rows: &[usize], _: &mut Rng, x: &mut [f32], y: &mut [f32], mask: &mut [f32]) {
        let dimensions = x.len() / rows.len().max(1);
        for (i, &row) in rows.iter().enumerate() {
            x[i * dimensions..(i + 1) * dimensions].copy_from_slice(&self.files[row].vector[..dimensions]);
            y[i] = f32::from(self.files[row].bad);
            mask[i] = 1.0;
        }
    }
}

pub fn is_held_out(sets: &BTreeSet<String>, share: f64) -> bool {
    held_out(sets, share, "held-out")
}

/// `None` unless both kinds of decisions are among the training files
pub fn train_moderation_model(
    files: &[ModerationFile],
    held_out_share: f64,
    hidden: usize,
    ban_precision: f64,
    visible_recall: f64,
    trained_at: NaiveDateTime,
) -> Option<ModerationModel> {
    let dimensions = files.first()?.vector.len();
    let (held_out_files, training): (Vec<&ModerationFile>, Vec<&ModerationFile>) = files.iter().partition(|file| is_held_out(file.sets, held_out_share));
    if !training.iter().any(|file| file.bad) || training.iter().all(|file| file.bad) {
        return None;
    }
    let (validation, fit): (Vec<&ModerationFile>, Vec<&ModerationFile>) = training.into_iter().partition(|file| held_out(file.sets, VALIDATION_SHARE, "validation"));
    let (shift, scale) = standardization(&fit.iter().flat_map(|file| file.vector[..dimensions].iter().copied()).collect::<Vec<_>>(), dimensions);
    let mlp = train(&Training { files: fit }, &Training { files: validation }, shift, scale, 1, &Options { hidden, ..Options::default() });
    let mut model = ModerationModel { mlp, meta: ModerationMeta { dimensions, ban: None, visible: None, auc: None, precision: None, trained_at } };
    let evaluation = model.evaluate(&held_out_files, ban_precision, visible_recall);
    model.meta = ModerationMeta { ban: evaluation.ban, visible: evaluation.visible, auc: evaluation.auc, precision: evaluation.precision, ..model.meta };
    Some(model)
}
