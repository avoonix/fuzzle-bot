use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use diesel::prelude::*;
use diesel::sql_types::{BigInt, Text};

use crate::database::sql_query;
use crate::tags::votes::ModelVotes;

use super::super::schema::*;
use super::{Database, DatabaseError};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagInput {
    pub file: String,
    pub tags: BTreeSet<String>,
    pub implied: BTreeSet<String>,
    pub yes: BTreeSet<String>,
    pub no: BTreeSet<String>,
    pub direct: usize,
    pub emojis: BTreeSet<String>,
    pub sets: BTreeSet<String>,
}

pub trait TagScorer: Send + Sync {
    fn votes(&self, inputs: &[TagInput]) -> Vec<BTreeMap<String, i64>>;
}

#[derive(Clone)]
pub struct PublicRule {
    pub min_votes: i64,
    pub model_yes: bool,
    pub model_no: bool,
    pub scorer: Arc<RwLock<Option<Arc<dyn TagScorer>>>>,
}

impl PublicRule {
    pub fn new(min_votes: i64) -> Self {
        Self {
            min_votes,
            model_yes: false,
            model_no: false,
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
    #[diesel(sql_type = BigInt)]
    sum: i64,
    #[diesel(sql_type = BigInt)]
    yes: i64,
}

pub(super) fn load_tag_inputs(conn: &mut SqliteConnection, files: Option<&[String]>) -> QueryResult<Vec<TagInput>> {
    let files_json = files.map(|files| serde_json::to_string(files).unwrap_or_default());
    let sums: Vec<VoteSum> = match &files_json {
        Some(files) => sql_query(
            "SELECT sticker_file_id AS file, tag, sum(vote) AS sum, max(vote = 1) AS yes FROM sticker_file_tag_vote
             WHERE NOT is_model AND sticker_file_id IN (SELECT value FROM json_each(?1)) GROUP BY sticker_file_id, tag",
        )
        .bind::<Text, _>(files)
        .load(conn)?,
        None => sql_query(
            "SELECT sticker_file_id AS file, tag, sum(vote) AS sum, max(vote = 1) AS yes FROM sticker_file_tag_vote v
             WHERE NOT is_model AND EXISTS (SELECT 1 FROM sticker s WHERE s.sticker_file_id = v.sticker_file_id) GROUP BY sticker_file_id, tag",
        )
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
            .filter(|sum| sum.sum >= 1)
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
        if sum.sum >= 1 {
            input.direct += 1;
            input.tags.extend(closure.get(&sum.tag).into_iter().flatten().cloned());
            input.tags.insert(sum.tag);
        } else if sum.sum <= -1 {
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
            let inputs = load_tag_inputs(conn, Some(files))?;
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

impl Database {
    pub const fn set_model_votes(&mut self, yes: bool, no: bool) {
        self.rule.model_yes = yes;
        self.rule.model_no = no;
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
        self.exec(move |conn| Ok(load_tag_inputs(conn, files.as_deref())?))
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
