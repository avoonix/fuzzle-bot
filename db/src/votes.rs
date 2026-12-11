use std::collections::{BTreeMap, BTreeSet};

use telegram::UserId;

pub type Votes = BTreeMap<(String, Option<UserId>), i64>;
pub type Closure = BTreeMap<String, BTreeSet<String>>;
pub type ModelVotes = BTreeMap<String, i64>;
pub type Weights = BTreeMap<UserId, f64>;

pub const SUM_MARGIN: f64 = 1e-9;

pub fn public_direct(votes: &Votes, model: &ModelVotes, weights: &Weights, min_votes: i64) -> BTreeSet<String> {
    let mut sums: BTreeMap<&String, f64> = BTreeMap::new();
    for ((tag, voter), vote) in votes {
        let weight = voter.and_then(|voter| weights.get(&voter)).copied().unwrap_or(1.0);
        let sum = sums.entry(tag).or_default();
        *sum = weight.mul_add(*vote as f64, *sum);
    }
    for (tag, vote) in model {
        *sums.entry(tag).or_default() += *vote as f64;
    }
    sums.into_iter()
        .filter(|(_, sum)| *sum >= min_votes as f64 - SUM_MARGIN)
        .map(|(tag, _)| tag.clone())
        .collect()
}

fn view_direct(votes: &Votes, model: &ModelVotes, weights: &Weights, user: UserId, min_votes: i64) -> BTreeSet<String> {
    let own = |tag: &String| votes.get(&(tag.clone(), Some(user))).copied();
    let mut view: BTreeSet<String> = public_direct(votes, model, weights, min_votes)
        .into_iter()
        .filter(|tag| own(tag) != Some(-1))
        .collect();
    view.extend(
        votes
            .iter()
            .filter(|((_, voter), vote)| *voter == Some(user) && **vote == 1)
            .map(|((tag, _), _)| tag.clone()),
    );
    view
}

fn with_implied(tags: BTreeSet<String>, closure: &Closure) -> BTreeSet<String> {
    let implied: Vec<String> = tags
        .iter()
        .flat_map(|tag| closure.get(tag))
        .flatten()
        .cloned()
        .collect();
    tags.into_iter().chain(implied).collect()
}

pub fn public_tags(
    votes: &Votes,
    model: &ModelVotes,
    weights: &Weights,
    closure: &Closure,
    min_votes: i64,
) -> BTreeSet<String> {
    with_implied(public_direct(votes, model, weights, min_votes), closure)
}

pub fn user_view(
    votes: &Votes,
    model: &ModelVotes,
    weights: &Weights,
    closure: &Closure,
    user: UserId,
    min_votes: i64,
) -> BTreeSet<String> {
    with_implied(view_direct(votes, model, weights, user, min_votes), closure)
}

pub fn vote(
    votes: &mut Votes,
    model: &ModelVotes,
    weights: &Weights,
    closure: &Closure,
    user: UserId,
    min_votes: i64,
    tag: &str,
    add: bool,
) {
    let key = |tag: &str| (tag.to_owned(), Some(user));
    let implies = |by: &String| by == tag || closure.get(by).is_some_and(|implied| implied.contains(tag));
    if add {
        if user_view(votes, model, weights, closure, user, min_votes).contains(tag) {
            return;
        }
        let implied = closure.get(tag).into_iter().flatten().map(String::as_str).chain([tag]);
        for implied in implied {
            if votes.get(&key(implied)) == Some(&-1) {
                votes.remove(&key(implied));
            }
        }
        if !user_view(votes, model, weights, closure, user, min_votes).contains(tag) {
            votes.insert(key(tag), 1);
        }
    } else {
        let implying: BTreeSet<String> = view_direct(votes, model, weights, user, min_votes)
            .into_iter()
            .filter(implies)
            .chain([tag.to_owned()])
            .collect();
        for implying in &implying {
            if votes.get(&key(implying)) == Some(&1) {
                votes.remove(&key(implying));
            }
        }
        let public = public_tags(votes, model, weights, closure, min_votes);
        for implying in implying.into_iter().filter(|tag| public.contains(tag)) {
            votes.insert(key(&implying), -1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closure() -> Closure {
        [
            ("fox", vec!["canine", "mammal"]),
            ("wolf", vec!["canine", "mammal"]),
            ("canine", vec!["mammal"]),
        ]
        .into_iter()
        .map(|(tag, implied)| (tag.to_owned(), implied.into_iter().map(str::to_owned).collect()))
        .collect()
    }

    fn votes(list: &[(&str, i64, i64)]) -> Votes {
        list.iter()
            .map(|(tag, user, vote)| ((tag.to_string(), Some(user_id(*user))), *vote))
            .collect()
    }

    fn user_id(n: i64) -> UserId {
        UserId::try_from(n).expect("valid user id")
    }

    fn set(tags: &[&str]) -> BTreeSet<String> {
        tags.iter().map(|tag| tag.to_string()).collect()
    }

    #[test]
    fn votes_follow_the_view() {
        let closure = closure();
        #[rustfmt::skip]
        let cases: &[(&str, &[(&str, i64, i64)], i64, &str, bool, &[(&str, i64, i64)], &[&str])] = &[
            ("a tap votes on the tag only", &[], 1, "fox", true, &[("fox", 1, 1)], &["fox", "canine", "mammal"]),
            ("adding a tag that is shown already does nothing", &[("fox", 2, 1)], 1, "canine", true, &[("fox", 2, 1)], &["fox", "canine", "mammal"]),
            ("removing withdraws an own yes", &[("fox", 1, 1)], 1, "fox", false, &[], &[]),
            ("removing a public tag is a no", &[("fox", 2, 1)], 1, "fox", false, &[("fox", 2, 1), ("fox", 1, -1)], &[]),
            ("removing an implied tag removes what implies it", &[("fox", 2, 1)], 1, "canine", false,
                &[("fox", 2, 1), ("fox", 1, -1), ("canine", 1, -1)], &[]),
            ("removing an implied tag keeps tags that don't imply it", &[("fox", 1, 1), ("mammal", 2, 1)], 1, "canine", false,
                &[("mammal", 2, 1)], &["mammal"]),
            ("adding withdraws an own no if that is enough", &[("fox", 2, 1), ("fox", 1, -1)], 1, "fox", true, &[("fox", 2, 1)], &["fox", "canine", "mammal"]),
            ("adding withdraws own nos on implied tags", &[("fox", 1, -1), ("canine", 1, -1)], 1, "fox", true, &[("fox", 1, 1)], &["fox", "canine", "mammal"]),
            ("a yes against a no shows as tagged but is not public", &[("fox", 2, -1)], 1, "fox", true,
                &[("fox", 2, -1), ("fox", 1, 1)], &[]),
            ("implications win over a no", &[("canine", 1, -1)], 2, "wolf", true, &[("canine", 1, -1), ("wolf", 2, 1)], &["wolf", "canine", "mammal"]),
            ("removing a tag that is gone from the tag list", &[("gone", 2, 1)], 1, "gone", false, &[("gone", 2, 1), ("gone", 1, -1)], &[]),
        ];
        for (name, before, user, tag, add, after, public) in cases {
            let mut v = votes(before);
            let model = ModelVotes::new();
            let weights = Weights::new();
            vote(&mut v, &model, &weights, &closure, user_id(*user), 1, tag, *add);
            assert_eq!(v, votes(after), "{name}");
            assert_eq!(public_tags(&v, &model, &weights, &closure, 1), set(public), "{name}");
            assert_eq!(user_view(&v, &model, &weights, &closure, user_id(*user), 1).contains(*tag), *add, "{name}");
        }
    }

    #[test]
    fn view_differs_from_public_by_own_votes() {
        let closure = closure();
        let v = votes(&[("fox", 2, 1), ("fox", 1, -1), ("wolf", 1, 1), ("wolf", 3, -1)]);
        let (model, weights) = (ModelVotes::new(), Weights::new());
        assert_eq!(user_view(&v, &model, &weights, &closure, user_id(1), 1), set(&["wolf", "canine", "mammal"]));
        assert_eq!(user_view(&v, &model, &weights, &closure, user_id(2), 1), set(&["fox", "canine", "mammal"]));
        assert_eq!(public_tags(&v, &model, &weights, &closure, 1), set(&[]));
        assert_eq!(public_tags(&votes(&[("fox", 2, 1)]), &model, &weights, &closure, 2), set(&[]));
    }
}
