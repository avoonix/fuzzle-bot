use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use crate::Category;
use crate::sql_query;
use crate::votes::{ModelVotes, SUM_MARGIN, Weights};
use diesel::prelude::*;
use diesel::sql_types::{BigInt, Bool, Double, Text};
use telegram::UserId;

use super::super::schema::*;
use super::{Database, DatabaseError};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagInput {
    pub file: String,
    pub tags: BTreeSet<String>,
    pub implied: BTreeSet<String>,
    pub yes: BTreeSet<String>,
    pub no: BTreeSet<String>,
    pub direct: usize,
    pub emojis: BTreeSet<String>,
    pub sets: BTreeSet<String>,
    pub mates: BTreeSet<String>,
    pub shares: BTreeMap<String, f32>,
}

pub trait TagScorer: Send + Sync {
    fn votes(&self, inputs: &[TagInput]) -> Vec<BTreeMap<String, i64>>;
}

#[derive(Clone)]
pub struct PublicRule {
    pub min_votes: i64,
    pub model_yes: bool,
    pub model_no: bool,
    pub weighted: bool,
    pub scorer: Arc<RwLock<Option<Arc<dyn TagScorer>>>>,
}

impl PublicRule {
    pub fn new(min_votes: i64) -> Self {
        Self {
            min_votes,
            model_yes: false,
            model_no: false,
            weighted: false,
            scorer: Arc::default(),
        }
    }

    const fn counts(&self, vote: i64) -> bool {
        if vote > 0 { self.model_yes } else { self.model_no }
    }
}

#[derive(QueryableByName)]
struct VoteSum {
    #[diesel(sql_type = Text)]
    file: String,
    #[diesel(sql_type = Text)]
    tag: String,
    #[diesel(sql_type = Double)]
    sum: f64,
    #[diesel(sql_type = BigInt)]
    yes: i64,
}

pub(super) fn load_tag_inputs(
    conn: &mut SqliteConnection,
    files: Option<&[String]>,
    weighted: bool,
) -> QueryResult<Vec<TagInput>> {
    let mut inputs = load_inputs(conn, files, weighted)?;
    let sets: Vec<String> = inputs
        .iter()
        .flat_map(|input| input.sets.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut members: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for chunk in sets.chunks(10_000) {
        for (set, file) in sticker::table
            .filter(sticker::sticker_set_id.eq_any(chunk))
            .select((sticker::sticker_set_id, sticker::sticker_file_id))
            .load::<(String, String)>(conn)?
        {
            members.entry(set).or_default().insert(file);
        }
    }
    let mut tags: BTreeMap<String, BTreeSet<String>> = inputs
        .iter()
        .map(|input| (input.file.clone(), input.tags.clone()))
        .collect();
    if files.is_some() {
        let missing: Vec<String> = members
            .values()
            .flatten()
            .filter(|file| !tags.contains_key(*file))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        tags.extend(
            load_inputs(conn, Some(&missing), weighted)?
                .into_iter()
                .map(|input| (input.file, input.tags)),
        );
    }
    for input in &mut inputs {
        input.mates = input
            .sets
            .iter()
            .flat_map(|set| members.get(set).into_iter().flatten())
            .filter(|file| **file != input.file)
            .cloned()
            .collect();
        let tagged: Vec<&BTreeSet<String>> = input
            .mates
            .iter()
            .filter_map(|mate| tags.get(mate))
            .filter(|tags| !tags.is_empty())
            .collect();
        for tag in tagged.iter().copied().flatten() {
            *input.shares.entry(tag.clone()).or_default() += 1.0 / tagged.len() as f32;
        }
    }
    Ok(inputs)
}

fn load_inputs(conn: &mut SqliteConnection, files: Option<&[String]>, weighted: bool) -> QueryResult<Vec<TagInput>> {
    let files_json = files.map(|files| serde_json::to_string(files).unwrap_or_default());
    let sums: Vec<VoteSum> = match &files_json {
        Some(files) => sql_query(
            "SELECT sticker_file_id AS file, tag, total(vote * coalesce(CASE WHEN ?2 THEN (SELECT vote_weight FROM user u WHERE u.id = v.user_id) END, 1)) AS sum,
                 max(vote = 1) AS yes FROM sticker_file_tag_vote v
             WHERE NOT is_model AND sticker_file_id IN (SELECT value FROM json_each(?1)) GROUP BY sticker_file_id, tag",
        )
        .bind::<Text, _>(files)
        .bind::<Bool, _>(weighted)
        .load(conn)?,
        None => sql_query(
            "SELECT sticker_file_id AS file, tag, total(vote * coalesce(CASE WHEN ?1 THEN (SELECT vote_weight FROM user u WHERE u.id = v.user_id) END, 1)) AS sum,
                 max(vote = 1) AS yes FROM sticker_file_tag_vote v
             WHERE NOT is_model AND EXISTS (SELECT 1 FROM sticker s WHERE s.sticker_file_id = v.sticker_file_id) GROUP BY sticker_file_id, tag",
        )
        .bind::<Bool, _>(weighted)
        .load(conn)?,
    };
    let stickers = sticker::table
        .select((sticker::sticker_file_id, sticker::sticker_set_id, sticker::emoji))
        .into_boxed();
    let stickers: Vec<(String, String, Option<String>)> = match files {
        Some(files) => stickers.filter(sticker::sticker_file_id.eq_any(files)).load(conn)?,
        None => stickers
            .filter(diesel::dsl::exists(
                sticker_file_tag_vote::table.filter(
                    sticker_file_tag_vote::sticker_file_id
                        .eq(sticker::sticker_file_id)
                        .and(sticker_file_tag_vote::is_model.eq(false)),
                ),
            ))
            .load(conn)?,
    };
    let closure = load_closure(
        conn,
        sums.iter()
            .filter(|sum| sum.sum >= 1.0 - SUM_MARGIN)
            .map(|sum| sum.tag.clone())
            .collect(),
    )?;
    let mut inputs: BTreeMap<String, TagInput> = files
        .into_iter()
        .flatten()
        .map(|file| {
            (
                file.clone(),
                TagInput {
                    file: file.clone(),
                    ..TagInput::default()
                },
            )
        })
        .collect();
    for sum in sums {
        let input = inputs.entry(sum.file.clone()).or_insert_with(|| TagInput {
            file: sum.file.clone(),
            ..TagInput::default()
        });
        if sum.yes == 1 {
            input.yes.insert(sum.tag.clone());
        }
        if sum.sum >= 1.0 - SUM_MARGIN {
            input.direct += 1;
            input.tags.extend(closure.get(&sum.tag).into_iter().flatten().cloned());
            input.tags.insert(sum.tag);
        } else if sum.sum <= -1.0 + SUM_MARGIN {
            input.no.insert(sum.tag);
        }
    }
    for input in inputs.values_mut() {
        input.implied = input
            .tags
            .iter()
            .flat_map(|tag| {
                closure
                    .get(tag)
                    .into_iter()
                    .flatten()
                    .filter(move |implied| *implied != tag)
            })
            .cloned()
            .collect();
    }
    for (file, set, emoji) in stickers {
        if let Some(input) = inputs.get_mut(&file) {
            input.sets.insert(set);
            input.emojis.extend(emoji);
        }
    }
    Ok(inputs.into_values().collect())
}

fn load_closure(
    conn: &mut SqliteConnection,
    tags: BTreeSet<String>,
) -> QueryResult<BTreeMap<String, BTreeSet<String>>> {
    let mut closure: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let tags = tags.into_iter().collect::<Vec<_>>();
    for chunk in tags.chunks(10_000) {
        for (tag, implied) in tag_closure::table
            .filter(
                tag_closure::tag
                    .ne(tag_closure::implied)
                    .and(tag_closure::tag.eq_any(chunk)),
            )
            .load::<(String, String)>(conn)?
        {
            closure.entry(tag).or_default().insert(implied);
        }
    }
    Ok(closure)
}

pub(super) fn rescore(conn: &mut SqliteConnection, files: &[String], rule: &PublicRule) -> QueryResult<()> {
    let scorer = rule
        .scorer
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let wanted = match scorer {
        Some(scorer) => {
            let inputs = load_tag_inputs(conn, Some(files), rule.weighted)?;
            inputs
                .iter()
                .map(|input| input.file.clone())
                .zip(scorer.votes(&inputs))
                .collect()
        }
        None => BTreeMap::new(),
    };
    for file in files {
        let current: BTreeMap<String, i64> = sticker_file_tag_vote::table
            .filter(
                sticker_file_tag_vote::sticker_file_id
                    .eq(file)
                    .and(sticker_file_tag_vote::is_model),
            )
            .select((sticker_file_tag_vote::tag, sticker_file_tag_vote::vote))
            .load::<(String, i64)>(conn)?
            .into_iter()
            .collect();
        let empty = BTreeMap::new();
        let wanted = wanted.get(file).unwrap_or(&empty);
        if &current == wanted {
            continue;
        }
        let model_row = |tag: &String| {
            sticker_file_tag_vote::sticker_file_id
                .eq(file)
                .and(sticker_file_tag_vote::tag.eq(tag.clone()))
                .and(sticker_file_tag_vote::is_model)
        };
        for tag in current.keys().filter(|tag| !wanted.contains_key(*tag)) {
            diesel::delete(sticker_file_tag_vote::table.filter(model_row(tag))).execute(conn)?;
        }
        for (tag, vote) in wanted.iter().filter(|(tag, vote)| current.get(*tag) != Some(vote)) {
            if current.contains_key(tag) {
                diesel::update(sticker_file_tag_vote::table.filter(model_row(tag)))
                    .set(sticker_file_tag_vote::vote.eq(vote))
                    .execute(conn)?;
            } else {
                diesel::insert_into(sticker_file_tag_vote::table)
                    .values((
                        sticker_file_tag_vote::sticker_file_id.eq(file),
                        sticker_file_tag_vote::tag.eq(tag),
                        sticker_file_tag_vote::is_model.eq(true),
                        sticker_file_tag_vote::vote.eq(vote),
                    ))
                    .execute(conn)?;
            }
        }
    }
    Ok(())
}

/// the users whose votes count less than 1, empty while the weighting is off
pub(super) fn load_weights(conn: &mut SqliteConnection, rule: &PublicRule) -> QueryResult<Weights> {
    if !rule.weighted {
        return Ok(Weights::new());
    }
    Ok(user::table
        .filter(user::vote_weight.lt(1.0))
        .select((user::id, user::vote_weight.assume_not_null()))
        .load::<(UserId, f64)>(conn)?
        .into_iter()
        .collect())
}

pub(super) fn load_model_votes(conn: &mut SqliteConnection, file: &str, rule: &PublicRule) -> QueryResult<ModelVotes> {
    Ok(sticker_file_tag_vote::table
        .filter(
            sticker_file_tag_vote::sticker_file_id
                .eq(file)
                .and(sticker_file_tag_vote::is_model),
        )
        .select((sticker_file_tag_vote::tag, sticker_file_tag_vote::vote))
        .load::<(String, i64)>(conn)?
        .into_iter()
        .filter(|(_, vote)| rule.counts(*vote))
        .collect())
}

#[derive(Debug, Clone, QueryableByName)]
pub struct HumanVote {
    #[diesel(sql_type = Text)]
    pub file: String,
    #[diesel(sql_type = Text)]
    pub tag: String,
    #[diesel(sql_type = diesel::sql_types::Nullable<BigInt>)]
    pub user: Option<i64>,
    #[diesel(sql_type = BigInt)]
    pub vote: i64,
}

impl Database {
    pub const fn set_model_votes(&mut self, yes: bool, no: bool) {
        self.rule.model_yes = yes;
        self.rule.model_no = no;
    }

    pub const fn set_trust_weighting(&mut self, on: bool) {
        self.rule.weighted = on;
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn human_votes(&self) -> Result<Vec<HumanVote>, DatabaseError> {
        self.exec(|conn| {
            Ok(sql_query(
                "SELECT sticker_file_id AS file, tag, user_id AS user, vote FROM sticker_file_tag_vote v
                 WHERE NOT is_model AND EXISTS (SELECT 1 FROM sticker s WHERE s.sticker_file_id = v.sticker_file_id)",
            )
            .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self, users), err(Debug))]
    pub async fn set_user_trust(&self, users: Vec<(i64, f64, i64, f64)>) -> Result<Vec<String>, DatabaseError> {
        self.exec(move |conn| {
            conn.immediate_transaction(|conn| {
                let before: BTreeMap<i64, f64> = user::table
                    .filter(user::vote_weight.is_not_null())
                    .select((user::id, user::vote_weight.assume_not_null()))
                    .load::<(i64, f64)>(conn)?
                    .into_iter()
                    .collect();
                let after: BTreeMap<i64, f64> = users.iter().map(|(id, _, _, weight)| (*id, *weight)).collect();
                let changed: Vec<i64> = before
                    .keys()
                    .chain(after.keys())
                    .filter(|id| (before.get(id).unwrap_or(&1.0) - after.get(id).unwrap_or(&1.0)).abs() > SUM_MARGIN)
                    .copied()
                    .collect();
                diesel::update(user::table)
                    .set((
                        user::reliability.eq(None::<f64>),
                        user::checked_votes.eq(None::<i64>),
                        user::vote_weight.eq(None::<f64>),
                    ))
                    .execute(conn)?;
                for (id, reliability, checked, weight) in users {
                    diesel::update(user::table.filter(user::id.eq(id)))
                        .set((
                            user::reliability.eq(reliability),
                            user::checked_votes.eq(checked),
                            user::vote_weight.eq(weight),
                        ))
                        .execute(conn)?;
                }
                sticker_file_tag_vote::table
                    .filter(sticker_file_tag_vote::user_id.eq_any(changed))
                    .select(sticker_file_tag_vote::sticker_file_id)
                    .distinct()
                    .load(conn)
            })
            .map_err(DatabaseError::from)
        })
        .await
    }

    pub fn set_tag_scorer(&self, scorer: Option<Arc<dyn TagScorer>>) {
        *self
            .rule
            .scorer
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = scorer;
    }

    #[tracing::instrument(skip(self, files), err(Debug))]
    pub async fn tag_inputs(&self, files: Option<Vec<String>>) -> Result<Vec<TagInput>, DatabaseError> {
        let weighted = self.rule.weighted;
        self.exec(move |conn| Ok(load_tag_inputs(conn, files.as_deref(), weighted)?))
            .await
    }

    #[tracing::instrument(skip(self, names, vocabulary), err(Debug))]
    pub async fn e621_tags(
        &self,
        names: Vec<String>,
        vocabulary: Vec<String>,
    ) -> Result<(BTreeMap<String, String>, BTreeSet<String>), DatabaseError> {
        self.exec(move |conn| {
            let mut aliases = BTreeMap::new();
            for chunk in names.chunks(10_000) {
                aliases.extend(
                    tag_alias::table
                        .filter(tag_alias::alias.eq_any(chunk))
                        .select((tag_alias::alias, tag_alias::tag))
                        .load::<(String, String)>(conn)?,
                );
            }
            let known = tag::table
                .filter(tag::id.eq_any(&vocabulary))
                .filter(
                    tag::source
                        .eq(1)
                        .and(tag::category.ne(Category::Artist))
                        .or(tag::category.eq(Category::Rating)),
                )
                .select(tag::id)
                .load::<String>(conn)?
                .into_iter()
                .collect();
            Ok((aliases, known))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn files_by_set(&self) -> Result<Vec<String>, DatabaseError> {
        self.exec(|conn| {
            let rows: Vec<String> = sticker::table
                .select(sticker::sticker_file_id)
                .order((sticker::sticker_set_id, sticker::sticker_file_id))
                .load(conn)?;
            let mut seen = std::collections::HashSet::new();
            Ok(rows.into_iter().filter(|file| seen.insert(file.clone())).collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn files_with_model_votes(&self) -> Result<Vec<String>, DatabaseError> {
        self.exec(|conn| {
            Ok(sticker_file_tag_vote::table
                .filter(sticker_file_tag_vote::is_model)
                .select(sticker_file_tag_vote::sticker_file_id)
                .distinct()
                .load(conn)?)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn model_vote_effects(&self) -> Result<(i64, i64), DatabaseError> {
        self.exec(|conn| {
            let public = || {
                sticker_file_tag::table.filter(
                    sticker_file_tag::sticker_file_id
                        .eq(sticker_file_tag_vote::sticker_file_id)
                        .and(sticker_file_tag::tag.eq(sticker_file_tag_vote::tag)),
                )
            };
            let model = || sticker_file_tag_vote::table.filter(sticker_file_tag_vote::is_model);
            let hide = model()
                .filter(sticker_file_tag_vote::vote.eq(-1))
                .filter(diesel::dsl::exists(public()))
                .count()
                .get_result(conn)?;
            let publish = model()
                .filter(sticker_file_tag_vote::vote.eq(2))
                .filter(diesel::dsl::not(diesel::dsl::exists(public())))
                .count()
                .get_result(conn)?;
            Ok((hide, publish))
        })
        .await
    }

    #[tracing::instrument(skip(self, files), err(Debug))]
    pub async fn refresh_files(&self, files: Vec<String>) -> Result<(), DatabaseError> {
        let rule = self.rule.clone();
        self.exec(move |conn| {
            conn.immediate_transaction(|conn| super::sticker_tagging::refresh_public_tags(conn, &files, &rule))
                .map_err(DatabaseError::from)
        })
        .await
    }
}
