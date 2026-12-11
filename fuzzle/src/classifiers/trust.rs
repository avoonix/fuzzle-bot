use std::collections::{BTreeMap, HashMap};

use db::HumanVote;

const OWNER: f64 = 0.98;
const PRIOR_VOTES: f64 = 10.0;
const MODEL_CAP: f64 = 0.05;
const ITERATIONS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UserTrust {
    pub reliability: f64,
    pub checked_votes: usize,
    pub weight: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Trust {
    pub users: BTreeMap<i64, UserTrust>,
    pub neutral: f64,
}

fn logit(p: f64) -> f64 {
    let p = p.clamp(1e-6, 1.0 - 1e-6);
    (p / (1.0 - p)).ln()
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

pub fn weight(reliability: f64, neutral: f64) -> f64 {
    if neutral <= 0.5 {
        return 1.0;
    }
    (logit(reliability) / logit(neutral)).clamp(0.0, 1.0)
}

pub fn compute(votes: &[HumanVote], model: &HashMap<(String, String), f64>) -> Trust {
    let mut items: BTreeMap<(&str, &str), Vec<(Option<i64>, i64)>> = BTreeMap::new();
    for vote in votes {
        items
            .entry((&vote.file, &vote.tag))
            .or_default()
            .push((vote.user, vote.vote));
    }
    let evidence: Vec<(f64, bool, &Vec<(Option<i64>, i64)>)> = items
        .iter()
        .map(|((file, tag), voters)| {
            let probability = model.get(&((*file).to_owned(), (*tag).to_owned()));
            let prior = probability.map_or(0.0, |p| logit(p.clamp(MODEL_CAP, 1.0 - MODEL_CAP)));
            (prior, probability.is_some() || voters.len() > 1, voters)
        })
        .collect();
    let mut reliability: HashMap<i64, f64> = HashMap::new();
    let mut neutral = 0.8;
    let mut counts: BTreeMap<i64, (f64, usize)> = BTreeMap::new();
    for _ in 0..ITERATIONS {
        counts.clear();
        for (prior, _, voters) in evidence.iter().filter(|(_, checked, _)| *checked) {
            let term = |(user, vote): &(Option<i64>, i64)| {
                let p = user.map_or(OWNER, |user| reliability.get(&user).copied().unwrap_or(neutral));
                logit(p) * *vote as f64
            };
            let total = prior + voters.iter().map(term).sum::<f64>();
            for voter in voters.iter().filter(|(user, _)| user.is_some()) {
                let yes = sigmoid(total - term(voter));
                let entry = counts.entry(voter.0.unwrap_or_default()).or_default();
                entry.0 += if voter.1 > 0 { yes } else { 1.0 - yes };
                entry.1 += 1;
            }
        }
        if !counts.is_empty() {
            neutral = counts.values().map(|(right, n)| right / *n as f64).sum::<f64>() / counts.len() as f64;
        }
        reliability = counts
            .iter()
            .map(|(user, (right, n))| (*user, PRIOR_VOTES.mul_add(neutral, *right) / (PRIOR_VOTES + *n as f64)))
            .collect();
    }
    Trust {
        users: counts
            .iter()
            .map(|(user, (_, n))| {
                let reliability = reliability[user];
                (
                    *user,
                    UserTrust {
                        reliability,
                        checked_votes: *n,
                        weight: weight(reliability, neutral),
                    },
                )
            })
            .collect(),
        neutral,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weight_edges() {
        assert!((weight(0.5, 0.9)).abs() < 1e-9, "a coin flip counts 0");
        assert!((weight(0.3, 0.9)).abs() < 1e-9, "worse than a coin flip is floored at 0");
        assert!((weight(0.95, 0.9) - 1.0).abs() < 1e-9, "above neutral is capped at 1");
        assert!((weight(0.9, 0.9) - 1.0).abs() < 1e-9);
        assert!((weight(0.2, 0.5) - 1.0).abs() < 1e-9, "no weighting without a neutral above a coin flip");
    }
}
