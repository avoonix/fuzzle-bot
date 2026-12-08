use std::collections::BTreeSet;

use chrono::NaiveDateTime;
use classifier::{
    FileError, Mlp, Options, Rng, Samples, precision_threshold, read_model, roc_auc, standardization, train,
    write_model,
};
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
    pub hide: Option<f32>,
    pub hide_auc: Option<f64>,
    pub hide_precision: Option<f64>,
    pub trained_at: NaiveDateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    Bad,
    Good,
    Hide,
}

pub struct ModerationModel {
    pub mlp: Mlp,
    pub meta: ModerationMeta,
}

pub struct ModerationFile<'a> {
    pub sets: &'a BTreeSet<String>,
    pub vector: &'a [f32],
    pub label: Label,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ModerationEvaluation {
    pub auc: Option<f64>,
    pub precision: Option<f64>,
    pub ban: Option<f32>,
    pub visible: Option<f32>,
    pub hide: Option<f32>,
    pub hide_auc: Option<f64>,
    pub hide_precision: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct ModerationTargets {
    pub ban_precision: f64,
    pub visible_recall: f64,
    pub hide_precision: f64,
}

fn precision_at(scores: &[f32], labels: &[bool], threshold: f32) -> f64 {
    let picked: Vec<bool> = scores
        .iter()
        .zip(labels)
        .filter(|(s, _)| **s >= threshold)
        .map(|(_, l)| *l)
        .collect();
    100.0 * picked.iter().filter(|&&l| l).count() as f64 / picked.len() as f64
}

fn held_out(sets: &BTreeSet<String>, share: f64, salt: &str) -> bool {
    !sets.is_empty() && sets.iter().all(|set| bucket(set, salt) < share)
}

impl ModerationModel {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FileError> {
        let (mlp, meta) = read_model(bytes)?;
        if mlp.outputs != 2 {
            return Err(FileError::Outputs { found: mlp.outputs, expected: 2 });
        }
        Ok(Self { mlp, meta })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, FileError> {
        write_model(&self.mlp, &self.meta)
    }

    pub fn logits(&self, vector: &[f32]) -> (f32, f32) {
        let logits = self.mlp.logits(&vector[..self.meta.dimensions]);
        (logits[0], logits[1])
    }

    pub fn band(&self, (ban, hide): (f32, f32)) -> Band {
        if self.meta.ban.is_some_and(|t| ban >= t) {
            Band::Sure
        } else if self.meta.visible.is_some_and(|t| ban >= t) || self.meta.hide.is_some_and(|t| hide >= t) {
            Band::Uncertain
        } else {
            Band::Visible
        }
    }

    pub fn evaluate(&self, held_out: &[&ModerationFile], targets: ModerationTargets) -> ModerationEvaluation {
        let logits: Vec<(Label, (f32, f32))> = held_out
            .iter()
            .map(|file| (file.label, self.logits(file.vector)))
            .collect();
        let (scores, labels): (Vec<f32>, Vec<bool>) = logits
            .iter()
            .filter(|(l, _)| *l != Label::Hide)
            .map(|(l, (ban, _))| (*ban, *l == Label::Bad))
            .unzip();
        let ban = precision_threshold(&scores, &labels, targets.ban_precision);
        let mut bans: Vec<f32> = scores
            .iter()
            .zip(&labels)
            .filter(|(_, bad)| **bad)
            .map(|(s, _)| *s)
            .collect();
        bans.sort_by(f32::total_cmp);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let visible = (!bans.is_empty()).then(|| bans[((1.0 - targets.visible_recall) * bans.len() as f64) as usize]);
        let (hide_scores, hide_labels): (Vec<f32>, Vec<bool>) = logits
            .iter()
            .filter(|(l, _)| *l != Label::Bad)
            .map(|(l, (_, hide))| (*hide, *l == Label::Hide))
            .unzip();
        let hide = precision_threshold(&hide_scores, &hide_labels, targets.hide_precision);
        ModerationEvaluation {
            auc: roc_auc(&scores, &labels).map(|auc| 100.0 * auc),
            precision: ban.map(|t| precision_at(&scores, &labels, t)),
            ban,
            visible: visible.map(|v| ban.map_or(v, |b| v.min(b))),
            hide,
            hide_auc: roc_auc(&hide_scores, &hide_labels).map(|auc| 100.0 * auc),
            hide_precision: hide.map(|t| precision_at(&hide_scores, &hide_labels, t)),
        }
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
            let label = self.files[row].label;
            x[i * dimensions..(i + 1) * dimensions].copy_from_slice(&self.files[row].vector[..dimensions]);
            (y[2 * i], mask[2 * i]) = (f32::from(label == Label::Bad), f32::from(label != Label::Hide));
            (y[2 * i + 1], mask[2 * i + 1]) = (f32::from(label == Label::Hide), f32::from(label != Label::Bad));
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
    options: &Options,
    targets: ModerationTargets,
    trained_at: NaiveDateTime,
) -> Option<ModerationModel> {
    let dimensions = files.first()?.vector.len();
    let (held_out_files, training): (Vec<&ModerationFile>, Vec<&ModerationFile>) =
        files.iter().partition(|file| is_held_out(file.sets, held_out_share));
    if !training.iter().any(|file| file.label == Label::Bad) || !training.iter().any(|file| file.label == Label::Good) {
        return None;
    }
    let (validation, fit): (Vec<&ModerationFile>, Vec<&ModerationFile>) = training
        .into_iter()
        .partition(|file| held_out(file.sets, VALIDATION_SHARE, "validation"));
    let (shift, scale) = standardization(
        &fit.iter()
            .flat_map(|file| file.vector[..dimensions].iter().copied())
            .collect::<Vec<_>>(),
        dimensions,
    );
    let mlp = train(&Training { files: fit }, &Training { files: validation }, shift, scale, 2, options);
    let meta = ModerationMeta {
        dimensions,
        ban: None,
        visible: None,
        auc: None,
        precision: None,
        hide: None,
        hide_auc: None,
        hide_precision: None,
        trained_at,
    };
    let mut model = ModerationModel { mlp, meta };
    let e = model.evaluate(&held_out_files, targets);
    model.meta = ModerationMeta {
        ban: e.ban,
        visible: e.visible,
        auc: e.auc,
        precision: e.precision,
        hide: e.hide,
        hide_auc: e.hide_auc,
        hide_precision: e.hide_precision,
        ..model.meta
    };
    Some(model)
}
