use crate::background_tasks::TagManagerService;
use crate::bot::RequestContext;
use crate::bot::not_found;
use crate::bot::{BotError, UserError};
use crate::inline::{InlineQueryData, SetOperation};
use crate::message::StartParameter;
use crate::services::EdgeService;
use crate::sticker::recommend;
use crate::text::{Markdown, Text, escape};
use crate::util::{create_tag_id, format_relative_time, group_by_time};
use db::{Database, Priority, Sticker};
use db::{DialogState, ReportReason, User, min_max};
use db::{Emoji, StickerId, StickerSetId};
use env::{Clock as _, Env, Rng as _};
use itertools::Itertools;
use search::Like;
use std::convert::TryFrom;
use std::sync::Arc;
use telegram::InlineQuery;
use telegram::UserId;
use telegram::{InlineQueryResult, InlineQueryResultArticle};
use tracing::warn;
use url::Url;

use super::TagKind;
use super::pagination::QueryPage;
use super::result_id::InlineQueryResultId;

// TODO: seems like switch_pm_text can not be updated dynamically (eg to abuse it and show the number of results, resolved tags, etc) -> find other way to show that info

const INLINE_QUERY_LIMIT: usize = 50;
const THUMBNAIL_SIZE: u32 = 200;

#[tracing::instrument(skip(rng, set))]
fn create_query_set(
    rng: &impl env::Rng,
    set: &db::StickerSet,
    info: Option<String>,
    thumb_url: String,
) -> Result<InlineQueryResult, BotError> {
    // // TODO: do not rely on this service for images (base64 does not work)
    let set_title = set.title_or_id();

    let content = Text::get_set_article_link(&set.id, &set_title);

    let mut article = InlineQueryResultArticle::new(
        InlineQueryResultId::Other(rng.next_u64().to_string()).to_string(),
        set_title,
        content,
    )
    .description(info.map_or_else(|| set.id.to_string(), |info| format!("{} • {}", set.id, info)));
    let thumbnail_url = Url::parse(&thumb_url)?;
    article = article.thumbnail(thumbnail_url, THUMBNAIL_SIZE);

    Ok(article.into())
}

#[tracing::instrument(skip(tag_manager))]
fn create_query_article(
    tag_manager: TagManagerService,
    tag: &str,
    command_str: &str,
    description: &str,
) -> Result<InlineQueryResult, BotError> {
    let category = tag_manager.get_category(tag).unwrap_or_default();
    let color = category.to_color_name();
    let name = category.to_human_name();
    // TODO: do not rely on this service for images (base64 does not work)
    let thumbnail_url = format!("https://placehold.co/{THUMBNAIL_SIZE}/{color}/black.png?text={name}");
    let thumbnail_url = Url::parse(&thumbnail_url)?;

    let content = escape(command_str);

    Ok(InlineQueryResultArticle::new(InlineQueryResultId::Tag(tag.to_string()).to_string(), tag, content)
        .thumbnail(thumbnail_url, THUMBNAIL_SIZE)
        .description(description)
        .into())
}

fn treat_missing_tags_as_errors(closest_tags: Vec<(String, Option<String>)>) -> Result<Vec<String>, UserError> {
    let missing = closest_tags
        .iter()
        .filter(|&(_, output)| output.is_none())
        .map(|(input, _)| input.clone())
        .collect_vec();
    if missing.is_empty() {
        Ok(closest_tags.into_iter().filter_map(|(_, output)| output).collect_vec())
    } else {
        Err(UserError::TagsNotFound(missing))
    }
}

pub async fn get_last_input_match_list_and_other_input_closest_matches(
    tags: Vec<Vec<String>>,
    tag_manager: TagManagerService,
) -> Result<(Vec<String>, Vec<String>), BotError> {
    if tags.is_empty() {
        return Ok((vec![], tag_manager.find_tags(&[]).await?));
    }
    let last_input = tags.last().cloned().unwrap_or_default();
    let other_len = tags.len() - 1;
    let other_input = tags
        .into_iter()
        .take(other_len)
        .map(|parts| parts.join("_"))
        .collect_vec();
    let other_input = treat_missing_tags_as_errors(tag_manager.closest_matching_tags(&other_input).await?)?;

    let suggested_tags = tag_manager.find_tags(&last_input).await?;

    Ok((other_input, suggested_tags))
}

#[tracing::instrument(skip(q, request_context))]
async fn search_tags_for_sticker_set<E: Env>(
    current_offset: QueryPage,
    tags: Vec<Vec<String>>,
    operation: SetOperation,
    set_name: StickerSetId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    // TODO: suggested tags for untag operation should only contain tags that the set contains
    let (other_tags, suggested_tags) =
        get_last_input_match_list_and_other_input_closest_matches(tags, request_context.tag_manager.clone()).await?;
    // TODO: if tags empty -> recommend tags from emojis/set name + fetch set
    let results = suggested_tags
        .into_iter()
        .skip(current_offset.skip())
        .take(current_offset.page_size())
        .map(|tag| {
            let all_tags_list = other_tags.iter().chain(std::iter::once(&tag)).join(",");
            let (command, description) = match operation {
                SetOperation::Tag => (
                    format!("/tagset {set_name} {all_tags_list}"),
                    format!("❗all stickers in set❗ add {all_tags_list}"),
                ),
                SetOperation::Untag => (
                    format!("/untagset {set_name} {all_tags_list}"),
                    format!("❗all stickers in set❗ remove {all_tags_list}"),
                ),
            };
            create_query_article(request_context.tag_manager.clone(), &tag, &command, &description)
        })
        .collect::<Result<Vec<_>, _>>()?;
    answer_page(&request_context, q.id, "tags", current_offset, results.len(), results, CACHE_MINUTE).await
}

const CACHE_NONE: u32 = 0;
const CACHE_MINUTE: u32 = 60;
const CACHE_FIVE_MINUTES: u32 = 300;

async fn answer_page<E: Env>(
    request_context: &RequestContext<E>,
    query_id: String,
    name: &str,
    offset: QueryPage,
    result_len: usize,
    results: Vec<InlineQueryResult>,
    cache_seconds: u32,
) -> Result<(), BotError> {
    require_some_results(name, offset, result_len)?;
    request_context
        .telegram
        .answer_inline_query(query_id, results)
        .next_offset(offset.next_query_offset(result_len))
        .cache_time(cache_seconds)
        .await?;
    Ok(())
}

async fn answer_personal_page<E: Env>(
    request_context: &RequestContext<E>,
    query_id: String,
    name: &str,
    offset: QueryPage,
    result_len: usize,
    results: Vec<InlineQueryResult>,
) -> Result<(), BotError> {
    require_some_results(name, offset, result_len)?;
    request_context
        .telegram
        .answer_inline_query(query_id, results)
        .next_offset(offset.next_query_offset(result_len))
        .cache_time(CACHE_NONE)
        .start_button(
            Text::switch_pm_text(request_context.telegram.env().rng().next_u64()),
            StartParameter::Greeting.to_string(),
        )
        .is_personal(true)
        .await?;
    Ok(())
}

fn require_some_results(name: &str, offset: QueryPage, current_result_count: usize) -> Result<(), UserError> {
    if offset.is_first_page() && current_result_count == 0 {
        Err(UserError::ListHasZeroResults(name.to_string()))
    } else {
        Ok(())
    }
}

#[tracing::instrument(skip(q, request_context))]
async fn search_tags_for_sticker<E: Env>(
    current_offset: QueryPage,
    tags: Vec<Vec<String>>,
    unique_id: StickerId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let sticker = request_context
        .database
        .get_sticker_by_id(&unique_id)
        .await?
        .ok_or_else(|| not_found(format!("sticker {unique_id}")))?;
    let sticker_tags = request_context
        .database
        .get_sticker_tags_by_file_id(&sticker.sticker_file_id)
        .await?;
    // TODO: change query

    // TODO: if tags empty -> recommend tags

    let (other_tags, suggested_tags) =
        get_last_input_match_list_and_other_input_closest_matches(tags, request_context.tag_manager.clone()).await?;

    let suggested_tags = suggested_tags.into_iter().filter(|tag| !sticker_tags.contains(tag));
    let results = suggested_tags
        .into_iter()
        .skip(current_offset.skip())
        .take(current_offset.page_size())
        .map(|tag| {
            let all_tags_list = other_tags.iter().chain(std::iter::once(&tag)).join(",");
            create_query_article(
                request_context.tag_manager.clone(),
                &tag,
                &format!("/tagsticker {unique_id} {all_tags_list}"),
                &format!("Tag this sticker: {all_tags_list}"),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    answer_page(&request_context, q.id, "tags", current_offset, results.len(), results, CACHE_NONE).await
}

#[tracing::instrument(skip(database, edge, user, tag_manager))]
pub async fn query_stickers<E: Env>(
    tags: Vec<String>,
    database: Database,
    edge: &EdgeService<E>,
    emoji: Vec<Emoji>,
    user: Arc<User>,
    tag_manager: TagManagerService,
    limit: usize,
    offset: usize,
    seed: i32,
    like: Option<Like>,
) -> Result<Vec<Sticker>, BotError> {
    // TODO: fall back to default blacklist if blacklist is not set
    let query_empty = tags.is_empty() && emoji.is_empty();

    let order = user.settings.clone().unwrap_or_default().order();
    let order = match order {
        db::StickerOrder::LatestFirst => db::Order::LatestFirst,
        db::StickerOrder::Random => db::Order::Random { seed },
    };

    let emoji = emoji
        .into_iter()
        .map(|emoji| emoji.to_string_without_variant())
        .collect_vec();

    let stickers = if query_empty && like.is_none() {
        let stickers = database
            .get_recently_used_stickers(user.id, i64::try_from(limit)?, i64::try_from(offset)?)
            .await?;
        if stickers.is_empty() {
            edge.find_stickers(vec![], user.blacklist.clone().into_inner(), vec![], limit, offset, order)
                .await?
        } else {
            stickers
        }
    } else {
        let (tags, query_blacklist): (Vec<String>, Vec<String>) =
            tags.into_iter().partition(|tag| !tag.starts_with('-'));
        let query_blacklist: Vec<String> = query_blacklist
            .into_iter()
            .map(|tag| tag.strip_prefix('-').unwrap_or(&tag).to_string())
            .collect(); // TODO: this should probably be done during parsing
        let (tags, query_blacklist) = (
            treat_missing_tags_as_errors(tag_manager.closest_matching_tags(&tags).await?)?,
            treat_missing_tags_as_errors(tag_manager.closest_matching_tags(&query_blacklist).await?)?,
        );

        let blacklist = user.blacklist.iter().cloned().chain(query_blacklist).collect_vec();

        // TODO: if tags are empty -> show the user's recently used or favorited (if implemented alread) stickers
        match like {
            Some(like) => edge
                .find_like(like, tags, blacklist, emoji, limit, offset)
                .await?
                .ok_or(UserError::TryAgainLater)?,
            None => edge.find_stickers(tags, blacklist, emoji, limit, offset, order).await?,
        }
    };

    Ok(stickers)
}

#[tracing::instrument(skip(request_context, q))]
async fn search_stickers<E: Env>(
    current_offset: QueryPage,
    tags: Vec<String>,
    emoji: Vec<Emoji>,
    like: Option<Like>,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let stickers = query_stickers(
        tags,
        request_context.database.clone(),
        &request_context.services.edge,
        emoji,
        request_context.user.clone(),
        request_context.tag_manager.clone(),
        current_offset.page_size(),
        current_offset.skip(),
        current_offset.seed(),
        like,
    )
    .await?;

    let sticker_result = stickers
        .into_iter()
        .map(|sticker| {
            InlineQueryResult::sticker(
                InlineQueryResultId::Sticker(sticker.id).to_string(),
                sticker.telegram_file_identifier,
            )
        })
        .collect_vec();

    // TODO: this button could switch to a web app; or the blacklist start parameter
    // also it should be possible to display the actually resolved tags
    answer_personal_page(&request_context, q.id, "stickers", current_offset, sticker_result.len(), sticker_result).await
}

#[tracing::instrument(skip(q, request_context))]
async fn search_tags_for_blacklist<E: Env>(
    current_offset: QueryPage,
    tags: Vec<String>,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let blacklist = &request_context.user.blacklist;
    let suggested_tags = request_context.tag_manager.find_tags(&tags).await?;
    let suggested_tags = suggested_tags.into_iter().filter(|tag| !blacklist.contains(tag));
    let results = suggested_tags
        .into_iter()
        .skip(current_offset.skip())
        .take(current_offset.page_size())
        .map(|tag| {
            create_query_article(
                request_context.tag_manager.clone(),
                &tag,
                &format!("/blacklisttag {tag}"),
                "Blacklist this tag",
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    answer_page(&request_context, q.id, "tags", current_offset, results.len(), results, CACHE_NONE).await
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_continuous_tag_query<E: Env>(
    current_offset: QueryPage,
    tags: Vec<Vec<String>>,
    operation: SetOperation,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let (other_tags, suggested_tags) =
        get_last_input_match_list_and_other_input_closest_matches(tags, request_context.tag_manager.clone()).await?;
    let results = suggested_tags
        .into_iter()
        .skip(current_offset.skip())
        .take(current_offset.page_size())
        .map(|tag| {
            let all_tags_list = other_tags.iter().chain(std::iter::once(&tag)).join(",");
            let (command, description) = match operation {
                SetOperation::Tag => (format!("/tagcontinuous {all_tags_list}"), format!("Add tags: {all_tags_list}")),
                SetOperation::Untag => {
                    (format!("/untagcontinuous {all_tags_list}"), format!("Remove tags: {all_tags_list}"))
                }
            };
            create_query_article(request_context.tag_manager.clone(), &tag, &command, &description)
        })
        .collect::<Result<Vec<_>, _>>()?;

    answer_page(&request_context, q.id, "tags", current_offset, results.len(), results, CACHE_FIVE_MINUTES).await
}

#[tracing::instrument(skip(request_context, q), err(Debug))]
pub async fn show_error<E: Env>(
    q: InlineQuery,
    request_context: RequestContext<E>,
    error: BotError,
) -> Result<(), BotError> {
    let error = error.end_user_error();
    let thumbnail_url = match error.1 {
        crate::bot::UserErrorSeverity::Error => Url::parse("https://fuzzle-bot.avoonix.com/assets/fuzzle_error.png")?,
        crate::bot::UserErrorSeverity::Info => Url::parse("https://fuzzle-bot.avoonix.com/assets/fuzzle_info.png")?,
    };

    let content = Markdown::escaped(&error.0);

    let error_message =
        InlineQueryResultArticle::new(InlineQueryResultId::Other("error".to_string()).to_string(), &error.0, content)
            .thumbnail(thumbnail_url, THUMBNAIL_SIZE)
            .into();

    request_context
        .telegram
        .answer_inline_query(q.id, vec![error_message])
        .next_offset("")
        .cache_time(CACHE_NONE)
        .start_button(
            Text::switch_pm_text(request_context.telegram.env().rng().next_u64()),
            StartParameter::Greeting.to_string(),
        )
        .is_personal(true)
        .await?;
    Ok(())
}

#[tracing::instrument(skip(request_context, q), err(Debug))]
pub async fn inline_query_handler<E: Env>(q: InlineQuery, request_context: RequestContext<E>) -> Result<(), BotError> {
    let query = InlineQueryData::try_from(q.query.clone())?;

    let current_offset =
        QueryPage::from_query_offset(&q.offset, INLINE_QUERY_LIMIT, request_context.telegram.env().rng())?;
    match query.clone() {
        InlineQueryData::SearchTagsForStickerSet { set_name, operation, tags } => {
            search_tags_for_sticker_set(current_offset, tags, operation, set_name, q, request_context).await
        }
        InlineQueryData::SearchTagsForSticker { unique_id, tags } => {
            search_tags_for_sticker(current_offset, tags, unique_id, q, request_context).await
        }
        InlineQueryData::SearchStickers { emoji, tags, text } => {
            let like = match text {
                Some(text) => Some(request_context.services.edge.text_like(text).await?),
                None => None,
            };
            search_stickers(current_offset, tags, emoji, like, q, request_context).await
        }
        InlineQueryData::SearchSimilarStickers { unique_id, tags, emoji } => {
            let file_id = request_context
                .database
                .get_sticker_by_id(&unique_id)
                .await?
                .ok_or(UserError::NoSuitableStickerFound)?
                .sticker_file_id;
            let found = request_context
                .services
                .import
                .wait_for_vectors(std::slice::from_ref(&file_id), Priority::Person, Some(request_context.user.id))
                .await?;
            if found.is_empty() {
                return Err(UserError::VectorNotFound.into());
            }
            let like = Like::Stickers {
                positive: vec![file_id.to_string()],
                negative: vec![],
            };
            search_stickers(current_offset, tags, emoji, Some(like), q, request_context).await
        }
        InlineQueryData::SearchLikePicture { picture_id, tags, emoji } => {
            let like = request_context
                .services
                .edge
                .picture_like(&picture_id)
                .ok_or(UserError::PictureExpired)?;
            search_stickers(current_offset, tags, emoji, Some(like), q, request_context).await
        }
        InlineQueryData::SearchTagsForBlacklist { tags } => {
            search_tags_for_blacklist(current_offset, tags, q, request_context).await
        }
        InlineQueryData::SearchTagsForContinuousTagMode { operation, tags } => {
            handle_continuous_tag_query(current_offset, tags, operation, q, request_context).await
        }
        InlineQueryData::TagCreatorTagId { tag_id, kind } => handle_tag_creator(q, request_context, tag_id, kind).await,
        InlineQueryData::ListMostDuplicatedStickers => {
            handle_most_duplicated_stickers(current_offset, q, request_context).await
        }
        InlineQueryData::ListMostUsedEmojis => handle_most_used_emojis(current_offset, q, request_context).await,
        InlineQueryData::TopOwners => handle_top_owners(current_offset, q, request_context).await,
        InlineQueryData::ListRecommendationModeRecommendations => {
            get_recommended_stickers_in_recommender_mode(current_offset, q, request_context).await
        }
        InlineQueryData::ListAllSetsThatContainSticker { sticker_id } => {
            handle_sticker_contained_query(current_offset, sticker_id, q, request_context).await
        }
        InlineQueryData::ListOverlappingSets { sticker_id } => {
            handle_overlapping_sets(current_offset, sticker_id, q, request_context).await
        }
        InlineQueryData::SetsByUserId { user_id } => {
            get_all_sticker_sets_owned_by_a_user(current_offset, user_id, q, request_context).await
        }
        InlineQueryData::ListSetStickersByDate { sticker_id } => {
            handle_stickers_by_date(current_offset, sticker_id, q, request_context).await
        }
        InlineQueryData::ListAllTagsFromSet { sticker_id } => {
            handle_all_set_tags(current_offset, sticker_id, q, request_context).await
        }
        InlineQueryData::AddToUserSet { sticker_id, set_title } => {
            handle_user_sets(current_offset, sticker_id, set_title, q, request_context).await
        }
        InlineQueryData::ReportSet { set_id } => handle_report(current_offset, set_id, q, request_context).await,
        InlineQueryData::ListAllSets { text } => list_all_sets(current_offset, text, q, request_context).await,
    }
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_sticker_contained_query<E: Env>(
    current_offset: QueryPage,
    sticker_id: StickerId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let file = request_context
        .database
        .get_sticker_file_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("file of sticker {sticker_id}")))?;
    let sets = request_context.database.get_sets_containing_file(&file.id).await?;

    let results = sets
        .into_iter()
        .skip(current_offset.skip())
        .take(current_offset.page_size())
        .map(|set| {
            create_query_set(
                request_context.telegram.env().rng(),
                &set,
                None,
                format!("https://fuzzle-bot.avoonix.com/thumbnails/sticker-set/{}/image.png", set.id),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    answer_page(&request_context, q.id, "sets", current_offset, results.len(), results, CACHE_NONE).await
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_all_set_tags<E: Env>(
    current_offset: QueryPage,
    sticker_id: StickerId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let set = request_context
        .database
        .get_sticker_set_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("set of sticker {sticker_id}")))?;
    let tags = request_context.database.get_all_sticker_set_tag_counts(&set.id).await?;

    let r = tags
        .into_iter()
        .skip(current_offset.skip())
        .take(current_offset.page_size())
        .map(|tag| {
            create_query_article(
                request_context.tag_manager.clone(),
                &tag.0,
                &tag.0, // TODO: proper command string
                &format!("{} stickers in this set have this tag", tag.1),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    answer_page(&request_context, q.id, "tags", current_offset, r.len(), r, CACHE_NONE).await
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_overlapping_sets<E: Env>(
    current_offset: QueryPage,
    sticker_id: StickerId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let main_set = request_context
        .database
        .get_sticker_set_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("set of sticker {sticker_id}")))?;
    let set_sticker_count = request_context
        .database
        .get_all_stickers_in_set(&main_set.id)
        .await?
        .len()
        .max(1); // TODO: separate query would probably be more efficient
    let sets = request_context.database.get_overlapping_sets(&main_set.id).await?;

    let results = sets
        .into_iter()
        .skip(current_offset.skip())
        .take(current_offset.page_size());
    let mut r = Vec::new();
    for (set_id, count) in results {
        // TODO: join in query + pagination in query
        let s = request_context
            .database
            .get_sticker_set_by_id(&set_id)
            .await?
            .ok_or_else(|| not_found(format!("sticker set {set_id}")))?;
        r.push(create_query_set(
            request_context.telegram.env().rng(),
            &s,
            {
                let p = {
                    #[expect(clippy::cast_possible_truncation)]
                    let percentage = ((count as f32 / set_sticker_count as f32) * 100.0).round() as i64;
                    format!("{percentage}%")
                };
                Some(if count == 1 {
                    format!("1 overlapping sticker ({p})")
                } else {
                    format!("{count}/{set_sticker_count} overlapping stickers ({p})")
                })
            },
            {
                let (smaller, bigger) = min_max(&set_id, &main_set.id);
                format!("https://fuzzle-bot.avoonix.com/thumbnails/compare-sticker-sets/{smaller}/{bigger}/image.png")
            },
        )?);
    }

    answer_page(&request_context, q.id, "sets", current_offset, r.len(), r, CACHE_NONE).await
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_most_used_emojis<E: Env>(
    current_offset: QueryPage,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let emojis = request_context
        .database
        .get_most_used_emojis(i64::try_from(current_offset.page_size())?, i64::try_from(current_offset.skip())?)
        .await?;

    let articles = emojis
        .into_iter()
        .enumerate()
        .map(|(index, (emoji, count))| {
            let rank = index + current_offset.skip() + 1;
            let thumbnail_url = format!("https://placehold.co/{THUMBNAIL_SIZE}/007f0e/black.png?text={rank}");
            let thumbnail_url = Url::parse(&thumbnail_url)?;
            let description = emoji.name().unwrap_or_default();
            Ok::<InlineQueryResult, BotError>(
                InlineQueryResultArticle::new(
                    InlineQueryResultId::Emoji(emoji.clone()).to_string(),
                    format!("{} {}", emoji.to_string_with_variant(), description),
                    Markdown::escaped(emoji.to_string_with_variant()),
                )
                .description(Markdown::escaped(format!("used by {count} stickers")))
                .thumbnail(thumbnail_url, THUMBNAIL_SIZE)
                .into(),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    answer_personal_page(&request_context, q.id, "emojis", current_offset, articles.len(), articles).await
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_most_duplicated_stickers<E: Env>(
    current_offset: QueryPage,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let stickers = request_context
        .database
        .get_most_duplicated_stickers(i64::try_from(current_offset.page_size())?, i64::try_from(current_offset.skip())?)
        .await?;

    let sticker_result = stickers
        .into_iter()
        .map(|sticker| {
            InlineQueryResult::sticker(
                InlineQueryResultId::Sticker(sticker.id).to_string(),
                sticker.telegram_file_identifier,
            )
        })
        .collect_vec();

    answer_personal_page(&request_context, q.id, "stickers", current_offset, sticker_result.len(), sticker_result).await
}

#[tracing::instrument(skip(q, request_context))]
async fn get_recommended_stickers_in_recommender_mode<E: Env>(
    current_offset: QueryPage,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let (positive_sticker_id, negative_sticker_id) = match request_context.dialog_state() {
        DialogState::Normal | DialogState::ContinuousTag { .. } => {
            return Err(UserError::InvalidMode.into());
        }
        DialogState::StickerRecommender { negative_sticker_id, positive_sticker_id } => {
            (positive_sticker_id, negative_sticker_id)
        }
        DialogState::TagCreator(_) => (vec![], vec![]), // TODO: use the example_sticker_id as positive, and don't have any negatives
    };
    let stickers = recommend(
        &request_context,
        &positive_sticker_id,
        &negative_sticker_id,
        current_offset.page_size(),
        current_offset.skip(),
    )
    .await?;

    let sticker_result = stickers
        .into_iter()
        .map(|sticker| {
            InlineQueryResult::sticker(
                InlineQueryResultId::Sticker(sticker.id).to_string(),
                sticker.telegram_file_identifier,
            )
        })
        .collect_vec();

    answer_personal_page(&request_context, q.id, "stickers", current_offset, sticker_result.len(), sticker_result).await
}

#[tracing::instrument(skip(request_context, q), err(Debug))]
pub async fn handle_tag_creator<E: Env>(
    q: InlineQuery,
    request_context: RequestContext<E>,
    tag_id: String,
    kind: TagKind,
) -> Result<(), BotError> {
    let thumbnail_url = "https://fuzzle-bot.avoonix.com/assets/fuzzle_happy.png".to_string();
    let thumbnail_url = Url::parse(&thumbnail_url)?;

    let tag_id = create_tag_id(&tag_id);

    let content = Markdown::escaped(format!("/settag {} {tag_id}", i64::from(kind)));

    let most_similar_tag = request_context.tag_manager.closest_matching_tag(&tag_id).await?;
    let existing_tag = request_context.database.get_tag_by_id(&tag_id).await?;
    if existing_tag.is_some() {
        return Err(UserError::AlreadyExists("tag".to_string()) // TODO: enable users to edit already existing tags
            .into());
    }

    let tag_creator_message = InlineQueryResultArticle::new(
        InlineQueryResultId::Other("tagcreator".to_string()).to_string(),
        match kind {
            TagKind::Main => "Set the main tag name",
            TagKind::Alias => "Add alias",
        },
        content.to_string(),
    )
    .description(tag_id)
    .thumbnail(thumbnail_url, THUMBNAIL_SIZE)
    .into();

    let mut articles = vec![tag_creator_message];

    if let Some(most_similar_tag) = most_similar_tag {
        let url = Url::parse("https://fuzzle-bot.avoonix.com/assets/fuzzle_info.png")?;

        let info_message = InlineQueryResultArticle::new(
            InlineQueryResultId::Other("tagcreatorinfo".to_string()).to_string(),
            "Similar tag already exists".to_string(),
            content,
        )
        .description(most_similar_tag)
        .thumbnail(url, THUMBNAIL_SIZE)
        .into();
        articles.push(info_message)
    }

    request_context
        .telegram
        .answer_inline_query(q.id, articles)
        .next_offset("")
        .cache_time(CACHE_NONE)
        .start_button(
            Text::switch_pm_text(request_context.telegram.env().rng().next_u64()),
            StartParameter::Greeting.to_string(),
        )
        .is_personal(true)
        .await?;
    Ok(())
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_user_sets<E: Env>(
    current_offset: QueryPage,
    sticker_id: StickerId,
    set_title: Option<String>,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let sets = request_context
        .database
        .get_owned_sticker_sets_by_bot(&request_context.config.telegram_bot_username, request_context.user.id)
        .await?;
    let sticker_file = request_context
        .database
        .get_sticker_file_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("file of sticker {sticker_id}")))?;

    let filter_term = &set_title.clone().unwrap_or_default().to_lowercase();

    let sets = sets
        .into_iter()
        .filter(|set| {
            set.id.to_lowercase().contains(filter_term)
                || set
                    .title
                    .as_ref()
                    .is_some_and(|title| title.to_lowercase().contains(filter_term))
        })
        .take(49);

    let mut articles = vec![];
    for set in sets {
        // TODO: use futuresunordered
        let url = format!("https://fuzzle-bot.avoonix.com/thumbnails/sticker-set/{}/image.png", set.id);
        let set_title = set.title_or_id();

        let sticker_in_set = request_context
            .database
            .sticker_set_contains_file(&set.id, &sticker_file.id)
            .await?;

        let content = Markdown::escaped(if let Some(ref sticker_id) = sticker_in_set {
            format!("/removesticker {} {}", set.id, sticker_id)
        } else {
            format!("/addsticker {} {}", set.id, sticker_id)
        });

        let rng = request_context.telegram.env().rng();
        let mut article = InlineQueryResultArticle::new(
            InlineQueryResultId::Other(rng.next_u64().to_string()).to_string(),
            set_title,
            content,
        )
        .description(if sticker_in_set.is_some() {
            "❌ Remove from this set"
        } else {
            "✅ Add to this set"
        });
        let thumbnail_url = Url::parse(&url)?;
        article = article.thumbnail(thumbnail_url, THUMBNAIL_SIZE);

        articles.push(article.into());
    }

    let set_title_with_fallback = set_title.clone().unwrap_or_else(|| "Stickers".to_string());

    let url = Url::parse("https://fuzzle-bot.avoonix.com/assets/fuzzle_happy.png")?;
    let content = Markdown::escaped(format!("/createset {sticker_id} {set_title_with_fallback}"));

    let info_message = InlineQueryResultArticle::new(
        InlineQueryResultId::Other("createset".to_string()).to_string(),
        format!("Create: {set_title_with_fallback}"),
        content,
    )
    .description(if set_title.is_none() {
        "Create a new set (add text to change the title)"
    } else {
        "Create a new set"
    })
    .thumbnail(url, THUMBNAIL_SIZE)
    .into();

    articles.push(info_message);

    request_context
        .telegram
        .answer_inline_query(q.id, articles)
        .next_offset("") // TODO: paginate
        .cache_time(CACHE_NONE)
        .await?;

    Ok(())
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_stickers_by_date<E: Env>(
    current_offset: QueryPage,
    sticker_id: StickerId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let set = request_context
        .database
        .get_sticker_set_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("set of sticker {sticker_id}")))?;

    let now = request_context.telegram.env().clock().now().naive_utc();
    let stickers = request_context.database.get_all_stickers_in_set(&set.id).await?;
    let groups = group_by_time(stickers, |sticker| sticker.created_at, |at| format_relative_time(at, now))
        .map(|(_, groups)| groups)
        .unwrap_or_default();

    let r = groups
        .into_iter()
        .flat_map(|(header, stickers)| {
            let mut res = vec![
                InlineQueryResultArticle::new(
                    InlineQueryResultId::Other(header.clone()).to_string(),
                    header.clone(),
                    Markdown::escaped(header),
                )
                .into(),
            ];
            for sticker in stickers {
                res.push(InlineQueryResult::sticker(
                    InlineQueryResultId::Sticker(sticker.id).to_string(),
                    sticker.telegram_file_identifier,
                ));
            }
            res
        })
        .skip(current_offset.skip())
        .take(current_offset.page_size())
        .collect_vec();

    answer_page(&request_context, q.id, "stickers", current_offset, r.len(), r, CACHE_NONE).await
}

#[tracing::instrument(skip(q, request_context))]
async fn get_all_sticker_sets_owned_by_a_user<E: Env>(
    current_offset: QueryPage,
    user_id: UserId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let sets = request_context
        .database
        .get_owned_sticker_sets(
            user_id,
            i64::try_from(current_offset.page_size())?,
            i64::try_from(current_offset.skip())?,
        )
        .await?;

    let mut r = Vec::new();
    for set in sets {
        r.push(create_query_set(
            request_context.telegram.env().rng(),
            &set,
            None,
            format!("https://fuzzle-bot.avoonix.com/thumbnails/sticker-set/{}/image.png", set.id),
        )?);
    }

    answer_page(&request_context, q.id, "sets", current_offset, r.len(), r, CACHE_NONE).await
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_top_owners<E: Env>(
    current_offset: QueryPage,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let stats = request_context
        .database
        .get_general_user_stats(i64::try_from(current_offset.page_size())?, i64::try_from(current_offset.skip())?)
        .await?;

    let articles = stats
        .into_iter()
        .map(|stat| {
            let username = stat.username.map_or_else(
                || {
                    stat.linked_tag.map_or_else(
                        || format!("Unknown User {}", stat.user_id),
                        |linked_tag| format!("~{}", linked_tag),
                    )
                },
                |username| format!("@{username}"),
            );
            Ok::<InlineQueryResult, BotError>(
                InlineQueryResultArticle::new(
                    InlineQueryResultId::User(stat.user_id).to_string(),
                    username,
                    Markdown::escaped(format!("/user {}", stat.user_id)),
                )
                .description(Markdown::escaped(format!("Owns {} sets", stat.set_count)))
                .into(),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    answer_personal_page(&request_context, q.id, "emojis", current_offset, articles.len(), articles).await
}

#[tracing::instrument(skip(q, request_context))]
async fn handle_report<E: Env>(
    current_offset: QueryPage,
    set_id: StickerSetId,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let reasons = [ReportReason::NotFurry, ReportReason::Other];
    let reasons = reasons
        .into_iter()
        .map(|reason| {
            let content = Markdown::escaped(
                format!("/reportset {} {}", i64::from(reason), set_id), // todo!
            );

            InlineQueryResultArticle::new(
                InlineQueryResultId::Other(i64::from(reason).to_string()).to_string(),
                reason.get_title(),
                content,
            )
            .description(reason.get_description())
            .into()
        })
        .collect_vec();

    request_context
        .telegram
        .answer_inline_query(q.id, reasons)
        .next_offset("")
        .cache_time(CACHE_NONE)
        .await?;

    Ok(())
}

#[tracing::instrument(skip(q, request_context))]
async fn list_all_sets<E: Env>(
    current_offset: QueryPage,
    text: String,
    q: InlineQuery,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    let (limit, offset) = (i64::try_from(current_offset.page_size())?, i64::try_from(current_offset.skip())?);
    let sets = if text.is_empty() {
        request_context.database.get_sticker_sets(limit, offset).await?
    } else {
        request_context
            .database
            .search_sticker_sets(&text, limit, offset)
            .await?
    };

    let mut r = Vec::new();
    for set in sets {
        r.push(create_query_set(
            request_context.telegram.env().rng(),
            &set,
            None,
            format!("https://fuzzle-bot.avoonix.com/thumbnails/sticker-set/{}/image.png", set.id),
        )?);
    }

    answer_page(&request_context, q.id, "sets", current_offset, r.len(), r, CACHE_MINUTE).await
}
