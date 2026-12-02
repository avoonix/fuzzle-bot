use crate::services::EdgeService;
use env::Env;
use std::str::FromStr;
use std::sync::Arc;

use crate::callback::tagging_keyboard;
use crate::bot::{BotError, TelegramExt, InternalError, RequestContext, UserError};
use crate::callback::{exit_mode, sticker_explore_keyboard, TagOperation};

use crate::database::{
    ContinuousTag, Database, DialogState, Order, ReportReason, Sticker, TagCreator,
};
use crate::database::Priority;
use crate::inline::{SetOperation, SimilarityAspect, TagKind};
use crate::message::message_handler::handle_readonly;
use crate::message::Keyboard;
use crate::qdrant::{StickerMatch, VectorDatabase};
use crate::sticker::resolve_file_hashes_to_sticker_ids_and_clean_up_unreferenced_files;
use crate::tags::suggest_tags;
use crate::text::{Markdown, Text};
use crate::util::{
    Required, StickerFileId, StickerId, StickerSetId, create_sticker_set_id, create_tag_id, set_name_literal, sticker_id_literal
};
use futures::future::try_join_all;
use itertools::Itertools;
use nom::bytes::complete::take_while1;
use nom::character::complete::{i64, multispace1};
use nom::combinator::{eof, map, map_res};
use nom::sequence::tuple;
use nom::{Finish, Parser};
use telegram::{ChatId, InputSticker, StickerFormat, UserId};
use num_traits::FromPrimitive;
use rand::RngExt;
use telegram::{
    InlineKeyboardButton, InlineKeyboardMarkup, KeyboardButton, KeyboardButtonRequestChat,
    KeyboardButtonRequestUsers, KeyboardMarkup,
};

use telegram::Message;

use super::{CommandError, parse_arg, send_sticker_with_tag_input, split_args, split_command, unescape_sticker_unique_id_from_command};

#[derive(Debug)]
pub struct TagList(Vec<String>);

impl FromStr for TagList {
    type Err = UserError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.split(",").map(|s| s.to_string()).collect_vec()))
    }
}

#[derive(Debug)]
pub enum HiddenCommand {
    TagSticker {
        sticker_unique_id: String,
        tag: TagList,
    },
    BlacklistTag { tag: String },
    TagSet { set_name: String, tag: TagList },
    UntagSet { set_name: String, tag: TagList },
    TagContinuous { tag: TagList },
    UntagContinuous { tag: TagList },
    Cancel,
    Random,
    AutoSuggest,
    SetTag { kind: TagKind, tag_id: String },
    CreateSet {
        sticker_id: String,
        set_title: String,
    },
    AddSticker { set_id: String, sticker_id: String },
    RemoveSticker { set_id: String, sticker_id: String },
    User { user_id: i64 },
    ReportSet {
        reason: ReportReason,
        set_id: String,
    },
}

fn report_set_custom_parser(input: &str) -> Result<(ReportReason, String), CommandError> {
    Ok(Finish::finish(map_res(
        tuple((i64, multispace1, set_name_literal)),
        |(reason, _, set_id)| {
            Ok::<_, anyhow::Error>((
                ReportReason::from_i64(reason).ok_or_else(|| anyhow::anyhow!("invalid reason"))?,
                set_id.to_string(),
            ))
        },
    ).parse(input))
    .map_err(|_| CommandError::InvalidArguments)?
    .1)
}

fn new_sticker_set_custom_parser(input: &str) -> Result<(String, String), CommandError> {
    Ok(Finish::finish(map(
        tuple((sticker_id_literal, multispace1, take_while1(|_| true), eof)),
        |(sticker_id, _, set_title, _)| (sticker_id.to_string(), set_title.to_string()),
    ).parse(input))
    .map_err(|_| CommandError::InvalidArguments)?
    .1)
}

async fn set_editor_keyboard<E: Env>(
    request_context: RequestContext<E>,
    sticker_id: &StickerId,
) -> Result<InlineKeyboardMarkup, InternalError> {
    match request_context.dialog_state() {
        DialogState::StickerRecommender {
            positive_sticker_id,
            negative_sticker_id,
        } => {
            // TODO: refactor is_favorited
            let sticker_user = request_context
                .database
                .get_sticker_user(sticker_id, request_context.user.id)
                .await?;
            let is_favorited = sticker_user.map_or(false, |su| su.is_favorite);

            Ok(Keyboard::recommender(
                sticker_id,
                &positive_sticker_id,
                &negative_sticker_id,
                is_favorited,
            ))
        }
        _ => sticker_explore_keyboard(sticker_id, request_context).await,
    }
}

impl HiddenCommand {
    pub fn parse(text: &str, bot_username: &str) -> Result<Self, CommandError> {
        let (name, args) = split_command(text, bot_username)?;
        Ok(match name {
            "tagsticker" => {
                let [sticker_unique_id, tag] = split_args(args)?;
                Self::TagSticker { sticker_unique_id: sticker_unique_id.to_string(), tag: parse_arg(tag)? }
            }
            "blacklisttag" => Self::BlacklistTag { tag: args.to_string() },
            "tagset" => {
                let [set_name, tag] = split_args(args)?;
                Self::TagSet { set_name: set_name.to_string(), tag: parse_arg(tag)? }
            }
            "untagset" => {
                let [set_name, tag] = split_args(args)?;
                Self::UntagSet { set_name: set_name.to_string(), tag: parse_arg(tag)? }
            }
            "tagcontinuous" => Self::TagContinuous { tag: parse_arg(args)? },
            "untagcontinuous" => Self::UntagContinuous { tag: parse_arg(args)? },
            "cancel" | "x" | "exit" => Self::Cancel,
            "random" => Self::Random,
            "autosuggest" => Self::AutoSuggest,
            "settag" => {
                let [kind, tag_id] = split_args(args)?;
                Self::SetTag { kind: parse_arg(kind)?, tag_id: tag_id.to_string() }
            }
            "createset" => {
                let (sticker_id, set_title) = new_sticker_set_custom_parser(args)?;
                Self::CreateSet { sticker_id, set_title }
            }
            "addsticker" => {
                let [set_id, sticker_id] = split_args(args)?;
                Self::AddSticker { set_id: set_id.to_string(), sticker_id: sticker_id.to_string() }
            }
            "removesticker" => {
                let [set_id, sticker_id] = split_args(args)?;
                Self::RemoveSticker { set_id: set_id.to_string(), sticker_id: sticker_id.to_string() }
            }
            "user" => {
                let [user_id] = split_args(args)?;
                Self::User { user_id: parse_arg(user_id)? }
            }
            "reportset" => {
                let (reason, set_id) = report_set_custom_parser(args)?;
                Self::ReportSet { reason, set_id }
            }
            _ => return Err(CommandError::Unknown(name.to_string())),
        })
    }

    #[tracing::instrument(skip(self, msg, request_context))]
    pub async fn execute<E: Env>(
        self,
        msg: Message,
        request_context: RequestContext<E>,
    ) -> Result<(), BotError> {
        match self {
            Self::ReportSet { reason, set_id } => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }

                request_context
                    .database
                    .create_moderation_task(
                        &crate::database::ModerationTaskDetails::ReportStickerSet {
                            set_id: set_id.into(),
                            reason,
                        },
                        request_context.user.id,
                    )
                    .await?;

                request_context
                    .telegram
                    .send_markdown(
                        request_context.user_id().private_chat(),
                        Markdown::escaped(
                            "Success! An admin should review your report soon(ish) :3",
                        ),
                    )
                    .await?;
            }
            Self::User { user_id } => {
                let user_id = UserId::try_from(user_id)?;
                let set_count = request_context
                    .database
                    .get_owned_sticker_set_count(user_id)
                    .await?;
                if set_count == 0 {
                    return Err(anyhow::anyhow!("user is not a set owner").into());
                    // TODO: user error?
                }
                let owner_username = request_context
                    .database
                    .get_username(crate::database::UsernameKind::User, user_id.private_chat())
                    .await?;
                let owner_tags = request_context
                    .database
                    .get_all_tags_by_linked_user_id(user_id)
                    .await?;
                let channel_usernames = request_context
                    .database
                    .get_usernames(
                        crate::database::UsernameKind::Channel,
                        owner_tags
                            .iter()
                            .filter_map(|tag| tag.linked_channel_id)
                            .collect_vec(),
                    )
                    .await?;
                let keyboard = Keyboard::owner_standalone(
                    Some(user_id),
                    set_count,
                    owner_username,
                    owner_tags,
                    channel_usernames,
                );

                request_context
                    .telegram
                    .send_markdown(msg.chat.id, Markdown::escaped("User Info"))
                    .reply_markup(keyboard)
                    .reply_to_message_id(msg.message_id)
                    .allow_sending_without_reply(true)
                    .await?;
            }
            Self::RemoveSticker { set_id, sticker_id } => {
                let sticker_id = sticker_id.into();
                let sticker = request_context
                    .database
                    .get_sticker_by_id(&sticker_id)
                    .await?
                    .required()?;
                let set_id = StickerSetId::from(set_id);
                let owner = request_context.database.get_sticker_set_by_id(&set_id).await?.and_then(|set| set.created_by_user_id);
                if sticker.sticker_set_id != set_id || owner != Some(request_context.user.id) {
                    return Err(UserError::NoPermissionForAction("remove sticker".to_string()).into());
                }
                let tags = request_context
                    .database
                    .get_sticker_tags(&sticker_id)
                    .await?
                    .into_iter()
                    .take(20)
                    .collect_vec();

                request_context
                    .telegram
                    .delete_sticker_from_set(sticker.telegram_file_identifier.clone())
                    .await?;
                request_context.database.delete_sticker(&sticker_id).await?;

                request_context
                    .telegram
                    .send_markdown(
                        msg.chat.id,
                        // TODO: proper text
                        Markdown::escaped(format!(
                            "Removed the sticker from the set: https://t.me/addstickers/{}\n\nThe set should update within an hour",
                            set_id
                        )),
                    )
                    .await?;
                if let Some(sticker) = request_context
                    .database
                    .get_some_sticker_by_file_id(&sticker.sticker_file_id)
                    .await?
                {
                    // sticker is deleted; find another equivalent sticker
                    request_context
                        .telegram
                        .send_sticker(msg.chat.id, sticker.telegram_file_identifier)
                        .reply_markup(set_editor_keyboard(request_context.clone(), &sticker.id).await?)
                        .reply_to_message_id(msg.message_id)
                        .allow_sending_without_reply(true)
                        .await?;
                }
            }
            Self::AddSticker { set_id, sticker_id } => {
                let sticker_id = sticker_id.into();
                let sticker = request_context
                    .database
                    .get_sticker_by_id(&sticker_id)
                    .await?
                    .required()?;
                let tags = request_context
                    .database
                    .get_sticker_tags(&sticker_id)
                    .await?
                    .into_iter()
                    .take(20)
                    .collect_vec();
                let set_id: StickerSetId = set_id.into();

                request_context
                    .telegram
                    .add_sticker_to_set(
                        request_context.user_id(),
                        set_id.to_string(),
                        InputSticker::new(
                            sticker.telegram_file_identifier.clone(),
                            StickerFormat::Static, // TODO: store format?
                            sticker.emoji.unwrap_or("😊".to_string()),
                            &tags,
                        ),
                    )
                    .await?;

                request_context.services.import.queue_fetch(&set_id, Priority::Person, Some(request_context.user_id()), None).await?;

                request_context
                    .telegram
                    .send_markdown(
                        msg.chat.id,
                        // TODO: proper text
                        Markdown::escaped(format!(
                            "Added the sticker to set: https://t.me/addstickers/{}\n\nThe set should update within an hour",
                            set_id
                        )),
                    )
                    .await?;
                request_context
                    .telegram
                    .send_sticker(msg.chat.id, sticker.telegram_file_identifier)
                    .reply_markup(set_editor_keyboard(request_context.clone(), &sticker.id).await?)
                    .reply_to_message_id(msg.message_id)
                    .allow_sending_without_reply(true)
                    .await?;
            }
            Self::CreateSet {
                sticker_id,
                set_title,
            } => {
                let set_id = create_sticker_set_id(
                    &set_title,
                    &request_context.config.telegram_bot_username,
                );
                let sticker_id = sticker_id.into();

                let sticker = request_context
                    .database
                    .get_sticker_by_id(&sticker_id)
                    .await?
                    .required()?;
                let tags = request_context
                    .database
                    .get_sticker_tags(&sticker_id)
                    .await?
                    .into_iter()
                    .take(20)
                    .collect_vec();
                let sticker_file = request_context
                    .database
                    .get_sticker_file_by_sticker_id(&sticker_id)
                    .await?
                    .required()?;

                request_context
                    .telegram
                    .create_new_sticker_set(
                        request_context.user_id(),
                        set_id.to_string(),
                        &set_title,
                        InputSticker::new(
                            sticker.telegram_file_identifier.clone(),
                            match sticker_file.sticker_type {
                                crate::database::StickerType::Animated => StickerFormat::Animated,
                                crate::database::StickerType::Video => StickerFormat::Video,
                                crate::database::StickerType::Static => StickerFormat::Static,
                            },
                            sticker.emoji.unwrap_or("😊".to_string()),
                            &tags,
                        ),
                    )
                    .await?;

                request_context
                    .database
                    .upsert_sticker_set_with_title(
                        &set_id,
                        &set_title,
                        Some(request_context.user.id),
                    )
                    .await?;
                request_context
                    .database
                    .upsert_sticker_set_with_creator(
                        &set_id,
                        request_context.user.id,
                        Some(request_context.user.id),
                    )
                    .await?;

                request_context.services.import.queue_fetch(&set_id, Priority::Person, Some(request_context.user_id()), None).await?;

                request_context
                    .telegram
                    .send_markdown(
                        msg.chat.id,
                        // TODO: proper text
                        Markdown::escaped(format!(
                            "Created sticker set: https://t.me/addstickers/{}",
                            set_id
                        )),
                    )
                    .await?;
                request_context
                    .telegram
                    .send_sticker(msg.chat.id, sticker.telegram_file_identifier)
                    .reply_markup(set_editor_keyboard(request_context.clone(), &sticker.id).await?)
                    .reply_to_message_id(msg.message_id)
                    .allow_sending_without_reply(true)
                    .await?;
            }
            Self::Random => {
                let request_context = if request_context.is_continuous_tag_state() {
                    exit_mode(request_context.clone(), false).await?
                } else {
                    request_context
                };
                let sticker = request_context
                    .database
                    .get_random_sticker_to_tag()
                    .await?
                    .required()?;
                send_sticker_with_tag_input(sticker, request_context.clone(), msg.chat.id, msg.message_id)
                    .await?;
            }
            Self::AutoSuggest => match request_context.dialog_state() {
                DialogState::ContinuousTag(ct) => {
                    suggest_sticker_continuous_tag(ct, &request_context, &msg).await?
                }
                DialogState::StickerRecommender {
                    positive_sticker_id,
                    negative_sticker_id,
                } => {
                    suggest_sticker_recommender(
                        positive_sticker_id,
                        negative_sticker_id,
                        &request_context,
                        &msg,
                    )
                    .await?
                }
                DialogState::Normal | DialogState::TagCreator(..) => {
                    return Err(UserError::InvalidMode.into())
                }
            },
            Self::TagSticker {
                sticker_unique_id,
                tag,
            } => {
                let sticker_unique_id = sticker_unique_id.into();
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }
                if !request_context.can_tag_stickers() {
                    return Err(anyhow::anyhow!(
                        "user is not permitted to tag stickers (hidden command)"
                    ))?;
                }
                let sticker = request_context
                    .database
                    .get_sticker_by_id(&sticker_unique_id)
                    .await?;
                if let Some(sticker) = sticker {
                    if let Some(tags) =
                        get_tag_implications_including_self(&tag.0, request_context.clone()).await?
                    {
                        request_context
                            .database
                            .vote_on_files(
                                vec![sticker.sticker_file_id.clone()],
                                tags,
                                vec![],
                                request_context.user.id,
                            )
                            .await?;
                        request_context.lift.request_recompute().await;
                    }
                    request_context
                        .telegram
                        .send_sticker(msg.chat.id, sticker.telegram_file_identifier) // TODO: fetch
                        // file id
                        // from
                        // database
                        .reply_markup(tagging_keyboard(&request_context, &sticker_unique_id, request_context.is_continuous_tag_state()).await?)
                        .await?;
                } else {
                    request_context
                        .telegram
                        .send_markdown(
                            msg.chat.id,
                            Markdown::escaped(format!(
                                "Could not find sticker `{}`",
                                sticker_unique_id.clone()
                            )),
                        )
                        .await?;
                }
            }
            Self::BlacklistTag { tag } => {
                let blacklist = request_context
                    .user
                    .blacklist
                    .clone()
                    .into_inner()
                    .into_iter()
                    .filter(|t| t != &tag)
                    .chain(std::iter::once(tag.clone()))
                    .collect_vec();
                request_context
                    .database
                    .update_user_blacklist(request_context.user.id, blacklist.clone().into())
                    .await?;
                request_context
                    .telegram
                    .send_markdown(msg.chat.id, Text::blacklist())
                    .reply_markup(Keyboard::blacklist(&blacklist))
                    .await?;
            }
            Self::TagSet { set_name, tag } => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }
                set_tag_operation(tag.0, set_name.into(), SetOperation::Tag, msg, request_context).await?;
            }
            Self::UntagSet { set_name, tag } => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }
                set_tag_operation(tag.0, set_name.into(), SetOperation::Untag, msg, request_context)
                    .await?;
            }
            Self::TagContinuous { tag } => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }
                modify_continuous_tag(tag.0, vec![], request_context, msg).await?;
            }
            Self::UntagContinuous { tag } => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }
                modify_continuous_tag(vec![], tag.0, request_context, msg).await?;
            }
            Self::SetTag { tag_id, kind } => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }
                set_tag_id(request_context, msg.chat.id, tag_id, kind, None).await?;
            }
            Self::Cancel => {
                exit_mode(request_context.clone(), true).await?;
            }
        }

        Ok(())
    }
}

async fn suggest_sticker<E: Env>(
    user_id: UserId,
    tag_state: &ContinuousTag,
    database: Database,
    vector_db: VectorDatabase,
    edge: &EdgeService<E>,
) -> Result<Sticker, BotError> {
    // TODO: also use selected_tags + excluded_tags in a vector_db query directly
    let seed = { rand::rng().random() };

    // TODO: limit stickers to only ones tagged by the current user?
    // TODO: also use excluded tags to find stickers and exclude those
    let stickers_already_tagged = edge
        .find_stickers(tag_state.add_tags.clone(), tag_state.remove_tags.clone(), vec![], 50, 0, Order::Random { seed })
        .await?;
    if stickers_already_tagged.is_empty() {
        return Err(UserError::NoSuitableStickerFound.into());
    }
    let sticker_file_ids = stickers_already_tagged
        .into_iter()
        .map(|sticker| sticker.sticker_file_id)
        .collect_vec();
    // last 30 elements as negative examples, only if they are not tagged with all add_tags tags
    let negative_examples = try_join_all(
        tag_state
            .already_recommended_sticker_file_ids
            .clone()
            .into_iter()
            .rev()
            .take(30)
            .map(|file_id| {
                let database = &database;
                let tag_state = &tag_state;
                async move {
                    // TODO: single query instead of 30 separate ones
                    let sticker_tags = database.get_sticker_tags_by_file_id(&file_id).await?;
                    for add_tag in &tag_state.add_tags {
                        if !sticker_tags.contains(add_tag) {
                            return Ok::<_, InternalError>(Some(file_id));
                        }
                    }
                    Ok::<_, InternalError>(None)
                }
            }),
    )
    .await?
    .into_iter()
    .filter_map(|tag| tag)
    .collect_vec();
    let stickers_similar_to_already_tagged = vector_db
        .find_similar_stickers(
            &sticker_file_ids,
            &negative_examples,
            crate::inline::SimilarityAspect::Embedding,
            0.0,
            100,
            0,
        )
        .await?;
    let stickers_similar_to_already_tagged = stickers_similar_to_already_tagged.unwrap_or_default();

    let sticker = pick_sticker(
        database.clone(),
        &stickers_similar_to_already_tagged,
        &tag_state.add_tags,
        &tag_state.already_recommended_sticker_file_ids,
    )
    .await?;

    let Some(sticker) = sticker else {
        return Err(UserError::NoSuitableStickerFound.into());
    };

    Ok(sticker)
}

async fn pick_sticker(
    database: Database,
    stickers_similar_to_already_tagged: &[StickerMatch],
    selected_tags: &[String],
    already_recommended_file_ids: &[StickerFileId],
) -> Result<Option<Sticker>, InternalError> {
    for StickerMatch { file_hash, .. } in stickers_similar_to_already_tagged {
        if already_recommended_file_ids.contains(file_hash) {
            continue;
        }
        let tags = database.get_sticker_tags_by_file_id(&file_hash).await?;
        // returns the sticker if at least one selected tag is not present
        for selected_tag in selected_tags {
            if !tags.contains(selected_tag) {
                let sticker = database.get_some_sticker_by_file_id(&file_hash).await?;
                if let Some(sticker) = sticker {
                    return Ok(Some(sticker));
                }
            }
        }
    }
    return Ok(None);
}

async fn get_tag_implications_including_self<E: Env>(
    tags: &[String],
    request_context: RequestContext<E>,
) -> Result<Option<Vec<String>>, InternalError> {
    // TODO: change return type?
    let tags = tags
        .into_iter()
        .map(|tag| {
            request_context
                .tag_manager
                .get_implications_including_self(&tag)
        })
        .flatten()
        .flatten()
        .sorted()
        .dedup()
        .collect_vec();
    Ok(if tags.is_empty() { None } else { Some(tags) })
}

fn add_new_tags_to_continuous_tag(
    current: Vec<String>,
    added: Vec<String>,
    fixed_tags_from_other_section: &[String],
) -> Vec<String> {
    current
        .into_iter()
        .chain(added)
        .filter(|tag| !fixed_tags_from_other_section.contains(tag))
        .sorted()
        .dedup()
        .collect_vec()
}

async fn modify_continuous_tag<E: Env>(
    new_add_tags: Vec<String>,
    new_remove_tags: Vec<String>,
    request_context: RequestContext<E>,
    msg: Message,
) -> Result<(), BotError> {
    let new_add_tags = new_add_tags
        .into_iter()
        .map(|tag| {
            request_context
                .tag_manager
                .get_implications_including_self(&tag)
                .unwrap_or_default()
        })
        .flatten()
        .collect_vec();
    let new_remove_tags = new_remove_tags
        .into_iter()
        .map(|tag| {
            request_context
                .tag_manager
                .get_implications_including_self(&tag)
                .unwrap_or_default()
        })
        .flatten()
        .collect_vec();
    let (state_changed, continuous_tag) = match request_context.dialog_state() {
        DialogState::ContinuousTag(ct) => (false, ct),
        _ => (true, Default::default()),
    };

    let remove_tags =
        add_new_tags_to_continuous_tag(continuous_tag.remove_tags, new_remove_tags, &new_add_tags);
    let add_tags =
        add_new_tags_to_continuous_tag(continuous_tag.add_tags, new_add_tags, &remove_tags);

    let new_dialog_state = DialogState::ContinuousTag(crate::database::ContinuousTag {
        add_tags: add_tags.clone(),
        remove_tags: remove_tags.clone(),
        already_recommended_sticker_file_ids: continuous_tag.already_recommended_sticker_file_ids,
    });
    request_context
        .database
        .update_dialog_state(request_context.user.id, &new_dialog_state)
        .await?;
    if state_changed {
        request_context.telegram.send_markdown(
                    msg.chat.id,
                    Markdown::escaped("You are now in continuous tag mode. Send stickers to tag them with all selected tags")
                )
                .reply_markup(
                    KeyboardMarkup::new(vec![
                        vec![
                           KeyboardButton::new("/continuoustagmode"),
                        ],
                        vec![
                           KeyboardButton::new("/autosuggest"),
                        ],
                        vec![
                           KeyboardButton::new("/cancel"),
                        ]
                    ],
                "Continuous Tag Mode")
            )
                .await?;
    }
    let message = request_context
        .telegram
        .send_markdown(
            msg.chat.id,
            Text::get_continuous_tag_mode_text(add_tags.as_slice(), remove_tags.as_slice()),
        )
        .reply_markup(Keyboard::make_continuous_tag_keyboard(
            true,
            add_tags.as_slice(),
            remove_tags.as_slice(),
        ))
        .await?;
    Ok(())
}

async fn set_tag_operation<E: Env>(
    tags: Vec<String>,
    set_name: StickerSetId,
    operation: SetOperation,
    msg: Message,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    if !request_context.can_tag_sets() {
        return Err(UserError::NoPermissionForAction("tag set".to_string()).into());
    }
    let message = match operation {
        SetOperation::Tag => {
            if let Some(tags) =
                get_tag_implications_including_self(&tags, request_context.clone()).await?
            {
                let taggings_changed = request_context
                    .database
                    .vote_on_set(&set_name, tags.clone(), vec![], request_context.user.id)
                    .await?;
                request_context.lift.request_recompute().await;
                Text::tagged_set(&set_name, &tags, taggings_changed)
            } else {
                Markdown::escaped("No tags changed".to_string())
            }
        }
        SetOperation::Untag => {
            let taggings_changed = request_context
                .database
                .vote_on_set(&set_name, vec![], tags.clone(), request_context.user.id)
                .await?;
            Text::untagged_set(&set_name, &tags, taggings_changed)
        }
    };
    request_context
        .telegram
        .send_markdown(
            msg.chat.id,
            message, // TODO: do not escape the `` -> tags should be inline code
        )
        .reply_to_message_id(msg.message_id)
        .allow_sending_without_reply(true)
        .reply_markup(Keyboard::make_set_keyboard(set_name))
        .await?;
    Ok(())
}

pub async fn set_tag_id<E: Env>(
    request_context: RequestContext<E>,
    chat_id: ChatId,
    tag_id: String,
    kind: TagKind,
    linked_user_id: Option<UserId>,
) -> Result<(), BotError> {
    let tag_id = create_tag_id(&tag_id);
    // TODO: validate with parser (and trim whitespace before)
    let (state_changed, mut tag_creator) = match request_context.dialog_state() {
        DialogState::TagCreator(tag_creator) => (false, (tag_creator)),
        _ => (
            true,
            (TagCreator {
                tag_id: tag_id.clone(),
                ..Default::default()
            }),
        ),
    };

    match kind {
        TagKind::Alias => {
            if !tag_creator.aliases.contains(&tag_id) {
                tag_creator.aliases.push(tag_id);
            }
        }
        TagKind::Main => tag_creator.tag_id = tag_id,
    }

    if let Some(linked_user_id) = linked_user_id {
        let username = request_context
            .database
            .get_username(crate::database::UsernameKind::User, linked_user_id.private_chat())
            .await?;
        if let Some(username) = username {
            tag_creator.linked_user = Some(linked_user_id);
        }
        // TODO: error if no username found?
    }

    let new_dialog_state = DialogState::TagCreator(tag_creator.clone());
    request_context
        .database
        .update_dialog_state(request_context.user.id, &new_dialog_state)
        .await?;
    if state_changed {
        let message = request_context
            .telegram
            .send_markdown(
                chat_id,
                Markdown::escaped("You are now in the tag creator."),
            )
            .reply_markup(KeyboardMarkup::new(
                vec![
                    vec![KeyboardButton::new("/tagcreator")],
                    vec![
                        KeyboardButton {
                            request_chat: Some(KeyboardButtonRequestChat {
                                request_id: 1,
                                chat_is_channel: true,
                                chat_has_username: true,
                                request_username: true,
                            }),
                            ..KeyboardButton::new("Link channel")
                        },
                        KeyboardButton {
                            request_users: Some(KeyboardButtonRequestUsers {
                                request_id: 2,
                                user_is_bot: false,
                                request_username: true,
                            }),
                            ..KeyboardButton::new("Link user")
                        },
                    ],
                    vec![KeyboardButton::new("/cancel")],
                ],
                "Tag Creator",
            ))
            .await?;
    }
    let message = request_context
        .telegram
        .send_markdown(
            chat_id,
            Markdown::escaped("tag creator text"), // TODO: better text, from Text struct
        )
        .reply_markup(Keyboard::tag_creator(&tag_creator))
        .await?;
    Ok(())
}

async fn suggest_sticker_continuous_tag<E: Env>(
    continuous_tag: ContinuousTag,
    request_context: &RequestContext<E>,
    msg: &Message,
) -> Result<(), BotError> {
    let sticker = suggest_sticker(
        request_context.user.id,
        &continuous_tag,
        request_context.database.clone(),
        request_context.vector_db.clone(),
        &request_context.services.edge,
    )
    .await?;

    let new_dialog_state = DialogState::ContinuousTag(ContinuousTag {
        add_tags: continuous_tag.add_tags,
        remove_tags: continuous_tag.remove_tags,
        already_recommended_sticker_file_ids: continuous_tag
            .already_recommended_sticker_file_ids
            .into_iter()
            .chain(std::iter::once(sticker.sticker_file_id))
            .collect_vec(),
    });
    request_context
        .database
        .update_dialog_state(request_context.user.id, &new_dialog_state)
        .await?;

    request_context
        .telegram
        .send_sticker(msg.chat.id, sticker.telegram_file_identifier)
        .reply_markup(Keyboard::continuous_tag_confirm(&sticker.id))
        .reply_to_message_id(msg.message_id)
        .allow_sending_without_reply(true)
        .await?;
    Ok(())
}

async fn suggest_sticker_recommender<E: Env>(
    positive: Vec<StickerId>,
    negative: Vec<StickerId>,
    request_context: &RequestContext<E>,
    msg: &Message,
) -> Result<(), BotError> {
    let positive_file_ids = request_context
        .database
        .get_sticker_file_ids_by_sticker_id(&positive)
        .await?;
    let mut negative_file_ids = request_context
        .database
        .get_sticker_file_ids_by_sticker_id(&negative)
        .await?;
    let recommended_file_hashes = request_context
        .vector_db
        .find_similar_stickers(
            &positive_file_ids,
            &negative_file_ids,
            SimilarityAspect::Embedding,
            0.0,
            50,
            0,
        )
        .await?
        .required()?;
    let recommended = resolve_file_hashes_to_sticker_ids_and_clean_up_unreferenced_files(
        request_context.database.clone(),
        request_context.vector_db.clone(),
        recommended_file_hashes,
    )
    .await?;

    let sticker_ids = recommended.into_iter().map(|m| m.sticker_id).collect_vec();
    for id in sticker_ids {
        if let Some(sticker) = request_context.database.get_sticker_by_id(&id).await? {
            send_sticker_with_tag_input(sticker, request_context.clone(), msg.chat.id, msg.message_id)
                .await?;
            return Ok(());
        }
    }

    return Err(UserError::NoSuitableStickerFound.into());
}
