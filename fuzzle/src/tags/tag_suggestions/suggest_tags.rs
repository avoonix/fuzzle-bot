use crate::background_tasks::{TagManagerService, LiftService};
use crate::bot::{BotError, InternalError};
use crate::database::Database;

use crate::qdrant::VectorDatabase;
use crate::tags::Category;
use crate::util::{Emoji, Required, StickerFileId, StickerId};
use itertools::Itertools;
use tracing::Instrument;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::image_tag_similarity::suggest_closest_tags;
use super::implied::suggest_tags_by_reverse_implication;
use super::owner_tags::suggest_owners_tags;
use super::same_set_tags::{
    suggest_tags_from_same_set, suggest_tags_from_sets_with_same_owner,
    suggest_tags_from_sets_with_same_sticker_file,
};
use super::similar_stickers_tags::suggest_tags_from_similar_stickers;
use super::similar_tags::suggest_similar_tags;
use super::ScoredTagSuggestion;

async fn empty_on_error(
    suggestions: impl Future<Output = Result<Vec<ScoredTagSuggestion>, InternalError>>,
) -> Result<Vec<ScoredTagSuggestion>, InternalError> {
    Ok(suggestions.await.unwrap_or_else(|err| {
        tracing::warn!("tag suggestions from vectors failed: {err}");
        vec![]
    }))
}

// TODO: refactor the whole module
// - `TagSuggestions` should be a map
// - each `Vec<ScoredTagSuggestion>` should also be a map

pub async fn clip_suggestions(
    file: &StickerFileId,
    sticker_tags: &[String],
    database: &Database,
    vector_db: &VectorDatabase,
    tag_manager: TagManagerService,
) -> Result<Vec<String>, InternalError> {
    let sources = tokio::try_join!(
        empty_on_error(suggest_tags_from_similar_stickers(database, vector_db, file, 0.7, 200)),
        empty_on_error(suggest_tags_from_similar_stickers(database, vector_db, file, 0.9, 30)),
        empty_on_error(suggest_similar_tags(database, vector_db, tag_manager.clone(), sticker_tags)),
        empty_on_error(suggest_closest_tags(database, vector_db, tag_manager, file)),
    )?;
    let merged = [sources.0, sources.1, sources.2, sources.3].into_iter().fold(vec![], ScoredTagSuggestion::merge);
    Ok(merged.into_iter().map(|s| s.tag).filter(|tag| !sticker_tags.contains(tag)).collect())
}

#[tracing::instrument(skip(tag_manager, database, lift_service, vector_db))]
pub async fn suggest_tags(
    sticker_id: &StickerId,
    tag_manager: TagManagerService,
    database: Database,
    lift_service: LiftService,
    vector_db: VectorDatabase,
    model: Option<(Vec<(String, f32)>, BTreeSet<String>)>,
) -> Result<Vec<String>, BotError> {
    let sticker = database.get_sticker_by_id(sticker_id).await?.required()?;
    let set = database
        .get_sticker_set_by_sticker_id(sticker_id)
        .await?
        .required()?;
    let sticker_tags = database.get_sticker_tags(sticker_id).await?;
    let emojis = database.get_sticker_emojis(sticker_id).await?;

    let metadata = tokio::try_join!(
        suggest_owners_tags(&database, set.created_by_user_id),
        suggest_tags_from_same_set(&database, &set.id),
        suggest_tags_from_sets_with_same_sticker_file(&database, &sticker.sticker_file_id),
        suggest_tags_from_sets_with_same_owner(&database, set.created_by_user_id),
        suggest_tags_by_reverse_implication(&sticker_tags, tag_manager.clone()),
    )?;
    let mut suggestions = vec![metadata.0, metadata.1, metadata.2, metadata.3, metadata.4];
    let sure_no = match model {
        Some((tags, sure_no)) => {
            suggestions.push(tags.into_iter().map(|(tag, score)| ScoredTagSuggestion::new(tag, f64::from(score))).collect());
            sure_no
        }
        None => {
            let vector_sources = tokio::try_join!(
                lift_service.suggest_tags_for_emojis(emojis),
                empty_on_error(suggest_tags_from_similar_stickers(&database, &vector_db, &sticker.sticker_file_id, 0.7, 200)),
                empty_on_error(suggest_tags_from_similar_stickers(&database, &vector_db, &sticker.sticker_file_id, 0.9, 30)),
                empty_on_error(suggest_similar_tags(&database, &vector_db, tag_manager.clone(), sticker_tags.as_slice())),
                empty_on_error(suggest_closest_tags(&database, &vector_db, tag_manager.clone(), &sticker.sticker_file_id)),
            )?;
            suggestions.extend([vector_sources.0, vector_sources.1, vector_sources.2, vector_sources.3, vector_sources.4]);
            BTreeSet::new()
        }
    };
    Ok(combine_suggestions_alt_1(suggestions, sticker_tags, &sure_no, tag_manager)?)
}

// #[tracing::instrument(skip(tag_manager))]
// fn combine_suggestions(
//     suggestions: TagSuggestions,
//     sticker_tags: Vec<String>,
//     tag_manager: TagManagerService,
// ) -> Vec<String> {
//     // TODO: weighting, etc:
//     let suggested_tags = suggestions
//         .db_based_sticker_tags_from_same_set
//         .into_iter()
//         .chain(suggestions.worker_based_tf_idf)
//         .chain(suggestions.clip_and_db_based_tags_from_similar_stickers)
//         .chain(suggestions.clip_text_embedding_based_on_existing_tags)
//         .chain(suggestions.tag_manager_based_reverse_implications)
//         .chain(suggestions.static_rule_based_emoji_and_set_name)
//         .chain(suggestions.static_default_tags)
//         .chain(suggestions.image_to_tag_similarity_based)
//         .collect_vec();
//     let suggested_tags = ScoredTagSuggestion::merge(suggested_tags, vec![]);

//     let mut limits = HashMap::new();
//     limits.insert(Category::General, 10);
//     limits.insert(Category::Species, 4);
//     limits.insert(Category::Meta, 5);

//     let result = suggested_tags
//         .into_iter()
//         .filter(|suggestion| !sticker_tags.contains(&suggestion.tag))
//         .filter(|suggestion| {
//             tag_manager
//                 .get_category(&suggestion.tag)
//                 .map(|category| {
//                     let entry = limits.entry(category).or_insert(2);
//                     *entry -= 1;
//                     *entry >= 0
//                 })
//                 .unwrap_or_default()
//         })
//         .take(16)
//         .map(|suggestion| suggestion.tag)
//         .collect_vec();
//     result
// }

// #[tracing::instrument(skip(tag_manager))]
// fn combine_suggestions_alt_1(
//     suggestions: Vec<Vec<ScoredTagSuggestion>>,
//     sticker_tags: Vec<String>,
//     tag_manager: TagManagerService,
// ) -> Vec<String> {
//     let suggestion_vec = suggestions
//         .into_iter()
//         .map(|s| {
//             let ranked: HashMap<_, _> = ScoredTagSuggestion::merge(
//                 ScoredTagSuggestion::add_implications(s, tag_manager.clone()),
//                 vec![],
//             )
//             .into_iter()
//             .enumerate()
//             .map(|(index, tag)| (tag.tag, index))
//             .collect();
//             ranked
//         })
//         .filter(|s| s.len() > 0)
//         .collect_vec();

//     let mut all_tags: HashMap<_, _> = suggestion_vec
//         .iter()
//         .flat_map(|s| s.iter().map(|(tag, _)| (tag.to_string(), 0)))
//         .collect();
//     for tags in suggestion_vec {
//         for (tag, value) in all_tags.iter_mut() {
//             let len = tags.len();
//             let score = tags.get(tag).unwrap_or(&len); // score = index in the original suggestion, or the length of the original suggestion if it does not exist
//             *value += (score * 100) / len; // every suggester can give a score between 0 and 100
//         }
//     }

//     let mut limits = HashMap::new();
//     limits.insert(Category::General, 15);
//     limits.insert(Category::Species, 5);
//     limits.insert(Category::Meta, 5);

//     let result = all_tags
//         .into_iter()
//         .sorted_unstable_by_key(|it| it.1)
//         .map(|it| it.0)
//         .filter(|suggestion| !sticker_tags.contains(&suggestion))
//         .filter(|suggestion| {
//             tag_manager
//                 .get_category(&suggestion)
//                 .map(|category| {
//                     let entry = limits.entry(category).or_insert(2);
//                     *entry -= 1;
//                     *entry >= 0
//                 })
//                 .unwrap_or_default()
//         })
//         .take(20)
//         // .map(|suggestion| suggestion.tag)
//         .collect_vec();
//     result
// }

#[tracing::instrument(skip(tag_manager))]
fn combine_suggestions_alt_1(
    suggestions: Vec<Vec<ScoredTagSuggestion>>,
    sticker_tags: Vec<String>,
    sure_no: &BTreeSet<String>,
    tag_manager: TagManagerService,
) -> Result<Vec<String>, InternalError> {
    let suggestion_vec = suggestions
        .into_iter()
        .map(|s| {
            ScoredTagSuggestion::merge(
                ScoredTagSuggestion::add_implications(s, tag_manager.clone()),
                vec![],
            )
            .into_iter()
            .take(30)
            .collect_vec()
        })
        .filter(|s| s.len() > 0)
        .collect_vec();

    let mut all_tags: HashMap<_, _> = suggestion_vec
        .iter()
        .flatten()
        .map(|suggestion| (suggestion.tag.clone(), 0))
        .collect();
    for tags in suggestion_vec {
        for ScoredTagSuggestion { tag, .. } in tags {
            *all_tags.entry(tag).or_default() += 1;
        }
    }

    let all_tags = filter(all_tags, sticker_tags.clone());

    let mut limits = HashMap::new();
    limits.insert(Category::General, 15);
    limits.insert(Category::Species, 5);
    limits.insert(Category::Meta, 5);

    let result = all_tags
        .into_iter()
        .sorted_unstable_by_key(|it| -it.1)
        .map(|it| it.0)
        .filter(|suggestion| !sticker_tags.contains(&suggestion) && !sure_no.contains(suggestion))
        .filter(|suggestion| {
            let category = tag_manager.get_category(&suggestion);
            category
                .map(|category| {
                    let entry = limits.entry(category).or_insert(2);
                    *entry -= 1;
                    *entry >= 0
                })
                .unwrap_or_default()
        })
        .take(20)
        .collect_vec();
    Ok(result)
}

fn filter(mut all_tags: HashMap<String, i32>, sticker_tags: Vec<String>) -> HashMap<String, i32> {
    let default_tags = [
        "ych_(character)",
        "questionable",
        "explicit",
        "safe",
        "solo",
        "diaper",
        "duo",
        "watersports",
        "young",
        "vore",
        "scat",
        "gore",
        "attribution",
        "male",
        "female",
        "ambiguous_gender",
    ];
    for tag in default_tags {
        all_tags.entry(tag.to_string()).or_default(); // add default tags with score 0
    }

    all_tags
}
