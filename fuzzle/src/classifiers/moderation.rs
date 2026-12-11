use std::collections::BTreeSet;

use chrono::NaiveDateTime;
use classifier::{
    FileError, Mlp, Options, Rng, Samples, precision_threshold, read_model, roc_auc, standardization, train,
    write_model,
};
use db::Label;
use serde::{Deserialize, Serialize};

use super::tag_model::bucket;

const VALIDATION_SHARE: f64 = 0.15;
pub const MIN_HELD_OUT_PER_LABEL: usize = 20;
const MIN_SEPARATION: f64 = 0.2;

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
    #[serde(default)]
    pub bad_share: Option<f64>,
    #[serde(default)]
    pub hide_share: Option<f64>,
    #[serde(default)]
    pub shadow: Option<ModerationEvaluation>,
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

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ModerationEvaluation {
    pub auc: Option<f64>,
    pub precision: Option<f64>,
    pub ban: Option<f32>,
    pub visible: Option<f32>,
    pub hide: Option<f32>,
    pub hide_auc: Option<f64>,
    pub hide_precision: Option<f64>,
    #[serde(default)]
    pub bad_share: Option<f64>,
    #[serde(default)]
    pub hide_share: Option<f64>,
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

fn share_at_or_above(sorted: &[f32], threshold: f32) -> f64 {
    (sorted.len() - sorted.partition_point(|s| *s < threshold)) as f64 / sorted.len() as f64
}

fn live_share(scores: &[f32], labels: &[bool], live: &[f32]) -> Option<f64> {
    let positives = labels.iter().filter(|&&l| l).count() as f64;
    let negatives = labels.len() as f64 - positives;
    if positives == 0.0 || negatives == 0.0 || live.is_empty() {
        return None;
    }
    let mut ranked: Vec<(f32, bool)> = scores.iter().copied().zip(labels.iter().copied()).collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (mut tp, mut fp, mut best) = (0.0, 0.0, (0.0, 0.0, 0.0f32));
    for (i, (score, label)) in ranked.iter().enumerate() {
        if *label {
            tp += 1.0;
        } else {
            fp += 1.0;
        }
        if ranked.get(i + 1).is_some_and(|next| next.0.total_cmp(score).is_eq()) {
            continue;
        }
        if tp / positives - fp / negatives > best.0 {
            best = (tp / positives - fp / negatives, fp / negatives, *score);
        }
    }
    let (separation, false_alarm, threshold) = best;
    (separation >= MIN_SEPARATION)
        .then(|| ((share_at_or_above(live, threshold) - false_alarm) / separation).clamp(0.0, 1.0))
}

fn live_threshold(scores: &[f32], labels: &[bool], live: &[f32], share: f64, target: f64) -> Option<(f32, f64)> {
    let mut positives: Vec<f32> = scores
        .iter()
        .zip(labels)
        .filter(|(_, l)| **l)
        .map(|(s, _)| *s)
        .collect();
    positives.sort_by(|a, b| b.total_cmp(a));
    let mut found = None;
    for (i, threshold) in positives.iter().enumerate() {
        let hit = (i + 1) as f64 / positives.len() as f64;
        let above = share_at_or_above(live, *threshold);
        let precision = (hit * share / above).min(1.0);
        if above > 0.0 && precision >= target {
            found = Some((*threshold, 100.0 * precision));
        }
    }
    found
}

fn held_out(sets: &BTreeSet<String>, share: f64, salt: &str) -> bool {
    !sets.is_empty() && sets.iter().all(|set| bucket(set, salt) < share)
}

impl ModerationModel {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FileError> {
        let (mlp, meta, _) = read_model(bytes)?;
        if mlp.outputs != 2 {
            return Err(FileError::Outputs { found: mlp.outputs, expected: 2 });
        }
        Ok(Self { mlp, meta })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, FileError> {
        write_model(&self.mlp, &self.meta, &[])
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

    fn sides(&self, held_out: &[&ModerationFile]) -> [(Vec<f32>, Vec<bool>); 2] {
        let logits: Vec<(Label, (f32, f32))> = held_out
            .iter()
            .map(|file| (file.label, self.logits(file.vector)))
            .collect();
        let side = |positive: Label, other: Label, pick: fn((f32, f32)) -> f32| {
            logits
                .iter()
                .filter(|(l, _)| *l != other)
                .map(|(l, logits)| (pick(*logits), *l == positive))
                .unzip()
        };
        [
            side(Label::Bad, Label::Hide, |l| l.0),
            side(Label::Hide, Label::Bad, |l| l.1),
        ]
    }

    pub fn evaluate(
        &self,
        held_out: &[&ModerationFile],
        targets: ModerationTargets,
        live: Option<&[&[f32]]>,
    ) -> ModerationEvaluation {
        let [(scores, labels), (hide_scores, hide_labels)] = self.sides(held_out);
        let Some(live) = live else {
            let ban = precision_threshold(&scores, &labels, targets.ban_precision);
            let hide = precision_threshold(&hide_scores, &hide_labels, targets.hide_precision);
            return ModerationEvaluation {
                auc: roc_auc(&scores, &labels).map(|auc| 100.0 * auc),
                precision: ban.map(|t| precision_at(&scores, &labels, t)),
                ban,
                visible: visible(&scores, &labels, targets, ban),
                hide,
                hide_auc: roc_auc(&hide_scores, &hide_labels).map(|auc| 100.0 * auc),
                hide_precision: hide.map(|t| precision_at(&hide_scores, &hide_labels, t)),
                bad_share: None,
                hide_share: None,
            };
        };
        let (mut live_bans, mut live_hides): (Vec<f32>, Vec<f32>) =
            live.iter().map(|vector| self.logits(vector)).unzip();
        live_bans.sort_by(f32::total_cmp);
        live_hides.sort_by(f32::total_cmp);
        let enough = |label: Label| {
            [label, Label::Good]
                .iter()
                .all(|l| held_out.iter().filter(|file| file.label == *l).count() >= MIN_HELD_OUT_PER_LABEL)
        };
        let bad_share = live_share(&scores, &labels, &live_bans).filter(|_| enough(Label::Bad));
        let hide_share = live_share(&hide_scores, &hide_labels, &live_hides).filter(|_| enough(Label::Hide));
        let ban =
            bad_share.and_then(|share| live_threshold(&scores, &labels, &live_bans, share, targets.ban_precision));
        let hide = hide_share
            .and_then(|share| live_threshold(&hide_scores, &hide_labels, &live_hides, share, targets.hide_precision));
        ModerationEvaluation {
            auc: roc_auc(&scores, &labels)
                .filter(|_| bad_share.is_some())
                .map(|auc| 100.0 * auc),
            precision: ban.map(|(_, precision)| precision),
            ban: ban.map(|(t, _)| t),
            visible: bad_share.and_then(|_| visible(&scores, &labels, targets, ban.map(|(t, _)| t))),
            hide: hide.map(|(t, _)| t),
            hide_auc: roc_auc(&hide_scores, &hide_labels)
                .filter(|_| hide_share.is_some())
                .map(|auc| 100.0 * auc),
            hide_precision: hide.map(|(_, precision)| precision),
            bad_share,
            hide_share,
        }
    }
}

/// the score that keeps `visible_recall` of the held-out bans out of sight, never above the ban threshold
fn visible(scores: &[f32], labels: &[bool], targets: ModerationTargets, ban: Option<f32>) -> Option<f32> {
    let mut bans: Vec<f32> = scores
        .iter()
        .zip(labels)
        .filter(|(_, bad)| **bad)
        .map(|(s, _)| *s)
        .collect();
    bans.sort_by(f32::total_cmp);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let visible = (!bans.is_empty()).then(|| bans[((1.0 - targets.visible_recall) * bans.len() as f64) as usize]);
    visible.map(|v| ban.map_or(v, |b| v.min(b)))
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
    live: &[&[f32]],
    live_rule: bool,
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
    let mlp = train(&Training { files: fit }, &Training { files: validation }, shift, scale, 2, options, None);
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
        bad_share: None,
        hide_share: None,
        shadow: None,
    };
    let mut model = ModerationModel { mlp, meta };
    let (held, live) =
        (model.evaluate(&held_out_files, targets, None), model.evaluate(&held_out_files, targets, Some(live)));
    let (e, shadow) = if live_rule { (live, held) } else { (held, live) };
    model.meta = ModerationMeta {
        ban: e.ban,
        visible: e.visible,
        auc: e.auc,
        precision: e.precision,
        hide: e.hide,
        hide_auc: e.hide_auc,
        hide_precision: e.hide_precision,
        bad_share: e.bad_share,
        hide_share: e.hide_share,
        shadow: Some(shadow),
        ..model.meta
    };
    Some(model)
}
