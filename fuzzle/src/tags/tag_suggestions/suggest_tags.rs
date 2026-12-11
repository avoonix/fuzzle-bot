use crate::background_tasks::{LiftService, TagManagerService};
use crate::bot::not_found;
use crate::bot::{BotError, InternalError};
use db::Category;
use db::Database;
use db::StickerId;
use itertools::Itertools;

use std::collections::{BTreeSet, HashMap};

use super::ScoredTagSuggestion;
use super::implied::suggest_tags_by_reverse_implication;
use super::owner_tags::suggest_owners_tags;
use super::same_set_tags::{
    suggest_tags_from_same_set, suggest_tags_from_sets_with_same_owner, suggest_tags_from_sets_with_same_sticker_file,
};

// TODO: refactor the whole module
// - `TagSuggestions` should be a map
// - each `Vec<ScoredTagSuggestion>` should also be a map

#[tracing::instrument(skip(tag_manager, database, lift_service))]
pub async fn suggest_tags(
    sticker_id: &StickerId,
    tag_manager: TagManagerService,
    database: Database,
    lift_service: LiftService,
    model: Option<(Vec<(String, f32)>, BTreeSet<String>)>,
) -> Result<Vec<String>, BotError> {
    let sticker = database
        .get_sticker_by_id(sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("sticker {sticker_id}")))?;
    let set = database
        .get_sticker_set_by_sticker_id(sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("set of sticker {sticker_id}")))?;
    let sticker_tags = database.get_sticker_tags_by_file_id(&sticker.sticker_file_id).await?;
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
            suggestions.push(
                tags.into_iter()
                    .map(|(tag, score)| ScoredTagSuggestion::new(tag, f64::from(score)))
                    .collect(),
            );
            sure_no
        }
        None => {
            suggestions.push(lift_service.suggest_tags_for_emojis(emojis)?);
            BTreeSet::new()
        }
    };
    Ok(combine_suggestions_alt_1(suggestions, sticker_tags, &sure_no, tag_manager)?)
}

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
            ScoredTagSuggestion::merge(ScoredTagSuggestion::add_implications(s, tag_manager.clone()), vec![])
                .into_iter()
                .take(30)
                .collect_vec()
        })
        .filter(|s| !s.is_empty())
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

    let all_tags = filter(all_tags);

    let mut limits = HashMap::new();
    limits.insert(Category::General, 15);
    limits.insert(Category::Species, 5);
    limits.insert(Category::Meta, 5);

    let result = all_tags
        .into_iter()
        .sorted_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)))
        .map(|it| it.0)
        .filter(|suggestion| !sticker_tags.contains(suggestion) && !sure_no.contains(suggestion))
        .filter(|suggestion| {
            let category = tag_manager.get_category(suggestion);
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

fn filter(mut all_tags: HashMap<String, i32>) -> HashMap<String, i32> {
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
