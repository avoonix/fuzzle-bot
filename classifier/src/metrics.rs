fn by_score_descending(scores: &[f32], labels: &[bool]) -> Vec<(f32, bool)> {
    let mut pairs: Vec<(f32, bool)> = scores.iter().copied().zip(labels.iter().copied()).collect();
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
    pairs
}

fn score_groups(scores: &[f32], labels: &[bool]) -> Vec<(f32, usize, usize)> {
    let mut groups: Vec<(f32, usize, usize)> = Vec::new();
    for (score, label) in by_score_descending(scores, labels) {
        match groups.last_mut() {
            Some(group) if group.0.total_cmp(&score).is_eq() => {}
            _ => groups.push((score, 0, 0)),
        }
        let group = groups.last_mut().expect("pushed above");
        if label { group.1 += 1 } else { group.2 += 1 }
    }
    groups
}

pub fn average_precision(scores: &[f32], labels: &[bool]) -> Option<f64> {
    let positives = labels.iter().filter(|&&l| l).count();
    if positives == 0 {
        return None;
    }
    let (mut tp, mut fp, mut ap) = (0usize, 0usize, 0.0);
    for (_, pos, neg) in score_groups(scores, labels) {
        tp += pos;
        fp += neg;
        ap = (pos as f64 / positives as f64).mul_add(tp as f64 / (tp + fp) as f64, ap);
    }
    Some(ap)
}

pub fn roc_auc(scores: &[f32], labels: &[bool]) -> Option<f64> {
    let positives = labels.iter().filter(|&&l| l).count();
    let negatives = labels.len() - positives;
    if positives == 0 || negatives == 0 {
        return None;
    }
    let (mut negatives_below, mut wins) = (negatives, 0.0);
    for (_, pos, neg) in score_groups(scores, labels) {
        negatives_below -= neg;
        wins = (pos as f64).mul_add(negatives_below as f64 + neg as f64 / 2.0, wins);
    }
    Some(wins / (positives as f64 * negatives as f64))
}

pub fn precision_threshold(scores: &[f32], labels: &[bool], target: f64) -> Option<f32> {
    let (mut tp, mut fp, mut threshold) = (0usize, 0usize, None);
    for (score, pos, neg) in score_groups(scores, labels) {
        tp += pos;
        fp += neg;
        if tp > 0 && tp as f64 / (tp + fp) as f64 >= target {
            threshold = Some(score);
        }
    }
    threshold
}
