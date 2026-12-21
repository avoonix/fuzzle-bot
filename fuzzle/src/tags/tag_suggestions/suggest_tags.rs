use crate::background_tasks::{LiftService, TagManagerService};
use crate::bot::BotError;
use crate::bot::not_found;
use db::Category;
use db::Database;
use db::StickerId;
use itertools::Itertools;

use std::collections::{BTreeSet, HashMap};

use super::ScoredTagSuggestion;
use super::owner_tags::suggest_owners_tags;
use super::same_set_tags::{suggest_tags_from_sets_with_same_owner, suggest_tags_from_sets_with_same_sticker_file};

const OWNER_SETS_WEIGHT: f64 = 0.1;

const DEFAULT_TAGS: [&str; 16] = [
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

    let (owner, owner_sets, file_sets) = tokio::try_join!(
        suggest_owners_tags(&database, set.created_by_user_id),
        suggest_tags_from_sets_with_same_owner(&database, set.created_by_user_id),
        suggest_tags_from_sets_with_same_sticker_file(&database, &sticker.sticker_file_id),
    )?;
    let (model_tags, sure_no) = model.unwrap_or_default();
    let lift = if model_tags.is_empty() {
        lift_service.suggest_tags_for_emojis(database.get_sticker_emojis(sticker_id).await?)?
    } else {
        vec![]
    };

    let primary = model_tags
        .into_iter()
        .map(|(tag, score)| ScoredTagSuggestion::new(tag, f64::from(score)))
        .chain(owner)
        .chain(
            owner_sets
                .into_iter()
                .map(|s| ScoredTagSuggestion::new(s.tag, s.score * OWNER_SETS_WEIGHT)),
        )
        .collect();

    let mut limits = HashMap::from([(Category::General, 15), (Category::Species, 5), (Category::Meta, 5)]);
    Ok([primary, file_sets, lift]
        .into_iter()
        .flat_map(|list| ScoredTagSuggestion::merge(list, vec![]))
        .map(|suggestion| suggestion.tag)
        .chain(DEFAULT_TAGS.map(String::from))
        .unique()
        .filter(|tag| !sticker_tags.contains(tag) && !sure_no.contains(tag))
        .filter(|tag| {
            tag_manager.get_category(tag).is_some_and(|category| {
                let entry = limits.entry(category).or_insert(2);
                *entry -= 1;
                *entry >= 0
            })
        })
        .take(20)
        .collect_vec())
}
