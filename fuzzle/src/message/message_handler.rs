use crate::bot::not_found;
use env::{Clock as _, Env};
use std::future::IntoFuture;
use std::sync::LazyLock;

use crate::callback::tagging_keyboard;
use crate::{
    bot::{BotError, RequestContext, TelegramExt, UserError},
    embedding_models,
    sticker::fetch_sticker_file,
    text::{Markdown, Text},
    util::parse_emoji,
};
use db::StickerId;
use db::StickerSetId;
use db::{DialogState, Emoji};
use itertools::Itertools;
use nom::Parser;
use nom::combinator::eof;
use nom::combinator::map;
use nom::{Finish, character::complete::multispace0};
use regex::Regex;
use telegram::{ChatShared, Message, MessageEntity, PhotoSize, Sticker, UsersShared};
use tracing::Instrument;
use url::Url;

use super::{
    Keyboard,
    command::{
        AdminCommand, CommandError, HiddenCommand, RegularCommand, fix_underline_command_separator_and_normalize,
    },
    send_sticker_with_tag_input,
};

const fn is_unknown_command(err: &CommandError) -> bool {
    matches!(err, CommandError::Unknown(_))
}

fn get_all_urls_from_entities<'a>(entities: impl IntoIterator<Item = (&'a MessageEntity, &'a str)>) -> Vec<Url> {
    entities
        .into_iter()
        .filter_map(|(entity, text)| match entity.kind.as_str() {
            "url" => Url::parse(text)
                .or_else(|_| Url::parse(&format!("https://{text}")))
                .ok(),
            "text_link" => entity.url.as_deref().and_then(|url| Url::parse(url).ok()),
            _ => None,
        })
        .collect_vec()
}

fn get_sticker_set_name_from_url(url: &Url) -> Option<StickerSetId> {
    match url.host_str() {
        Some("t.me") => {
            let path = url.path();
            path.starts_with("/addstickers/")
                .then(|| path.trim_start_matches("/addstickers/").trim_end_matches('/').into())
        }
        _ => None,
    }
}

fn find_sticker_set_urls(msg: &Message) -> Vec<StickerSetId> {
    let urls = get_all_urls_from_entities(msg.entities());
    urls.iter().filter_map(get_sticker_set_name_from_url).collect_vec()
}

async fn handle_sticker_sets<E: Env>(
    msg: &Message,
    potential_sticker_set_names: Vec<StickerSetId>,
    request_context: RequestContext<E>,
) -> Result<(), BotError> {
    if potential_sticker_set_names.len() == 1 {
        let sticker = request_context
            .database
            .get_all_stickers_in_set(&potential_sticker_set_names[0])
            .await?
            .into_iter()
            .next();
        if let Some(sticker) = sticker {
            // message only contains a single set which already exists, show the first sticker
            send_sticker_with_tag_input(sticker, request_context, msg.chat.id, msg.message_id).await?;
            return Ok(());
        }
    }
    for set_name in &potential_sticker_set_names {
        request_context
            .services
            .import
            .refetch_if_stale(set_name, Some(request_context.user_id()))
            .await?;
    }

    request_context
        .telegram
        .send_markdown(msg.chat.id, Text::get_processed_sticker_sets_text(potential_sticker_set_names))
        .reply_to_message_id(msg.message_id)
        .await?;
    Ok(())
}

fn emoji_search_command(input: &str) -> Option<Emoji> {
    Finish::finish(map((multispace0, parse_emoji, multispace0, eof), |(_, emoji, _, _)| emoji).parse(input))
        .map(|(_, emoji)| emoji)
        .ok()
}

async fn emoji_search_command_execute<E: Env>(
    msg: &Message,
    request_context: &RequestContext<E>,
    emoji: &Emoji,
) -> Result<(), BotError> {
    request_context
        .telegram
        .send_markdown(msg.chat.id, Markdown::escaped(format!("You sent a {} emoji", emoji.to_string_with_variant())))
        .reply_markup(Keyboard::emoji_article(emoji))
        .await?;
    Ok(())
}

#[tracing::instrument(skip(request_context, msg))]
async fn handle_text_message<E: Env>(
    text: &str,
    request_context: RequestContext<E>,
    msg: Message,
) -> Result<(), BotError> {
    let text = &fix_underline_command_separator_and_normalize(text);

    if let Some(emoji) = emoji_search_command(text) {
        return emoji_search_command_execute(&msg, &request_context, &emoji).await;
    }

    if !text.starts_with("/") {
        return Ok(());
    }

    match RegularCommand::parse(text, &request_context.config.telegram_bot_username) {
        Ok(command) => {
            return command.execute(msg, request_context).await;
        }
        Err(err) => {
            if !is_unknown_command(&err) {
                return Err(UserError::CommandError(err).into());
            }
            // ignore unknown command errors
        }
    }

    let err = match HiddenCommand::parse(text, &request_context.config.telegram_bot_username) {
        Ok(command) => {
            return command.execute(msg, request_context).await;
        }
        Err(err) => err,
    };

    if request_context.is_admin() {
        if is_unknown_command(&err) {
            match AdminCommand::parse(text, &request_context.config.telegram_bot_username) {
                Ok(command) => command.execute(msg, request_context).await,
                Err(err) => Err(UserError::CommandError(err).into()),
            }
        } else {
            Err(UserError::CommandError(err).into())
        }
    } else {
        Err(UserError::CommandError(err).into())
    }
}

#[tracing::instrument(skip(request_context, msg), err(Debug))]
pub async fn show_error<E: Env>(
    msg: Message,
    request_context: RequestContext<E>,
    error: BotError,
) -> Result<(), BotError> {
    let error = error.end_user_error();
    let icon = match error.1 {
        crate::bot::UserErrorSeverity::Error => "⚠️",
        crate::bot::UserErrorSeverity::Info => "ℹ️",
    };
    request_context
        .telegram
        .send_markdown(msg.chat.id, Markdown::escaped(format!("{icon} {}", error.0)))
        .reply_to_message_id(msg.message_id)
        .allow_sending_without_reply(true)
        .disable_notification(false)
        .await?;
    Ok(())
}

static USERNAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[_a-zA-Z0-9]+$").expect("static regex to compile"));

#[tracing::instrument(skip(request_context, msg), err(Debug))]
pub async fn message_handler<E: Env>(msg: Message, request_context: RequestContext<E>) -> Result<(), BotError> {
    for user in msg.mentioned_users() {
        if let Some(username) = &user.username {
            request_context
                .database
                .add_username_details(username, db::UsernameKind::User, user.id.private_chat())
                .await?;
        }
    }
    for chat in msg.mentioned_chats() {
        if let Some(username) = &chat.username {
            request_context
                .database
                .add_username_details(username, db::UsernameKind::Channel, chat.id)
                .await?;
        }
    }
    for (entity, text) in msg.entities() {
        let urls = get_all_urls_from_entities([(entity, text)]);
        for url in urls {
            match url.host_str() {
                Some("t.me") | Some("telegram.me") => {
                    let path = url.path();
                    let path = path.trim_start_matches("/").trim_end_matches('/');
                    let matched = USERNAME.is_match(path);
                    if matched {
                        request_context.database.add_username(path).await?;
                    }
                }
                _ => {}
            }
        }
        if entity.kind == "mention" && text.starts_with("@") {
            let text = text.trim_start_matches("@");
            let matched = USERNAME.is_match(text);
            if matched {
                request_context.database.add_username(text).await?;
            }
        }
    }
    let potential_sticker_set_names = find_sticker_set_urls(&msg);
    if !potential_sticker_set_names.is_empty() {
        handle_sticker_sets(&msg, potential_sticker_set_names, request_context).await
    } else if let Some(text) = msg.text.as_deref() {
        handle_text_message(text, request_context, msg.clone()).await
    } else if let Some(sticker) = msg.sticker.as_ref() {
        handle_sticker_message(sticker, request_context, msg.clone()).await
    } else if let Some(photo) = photo_for_embedding(&msg.photo) {
        handle_photo_message(photo, request_context, msg.clone()).await
    } else if let Some(shared_chat) = msg.chat_shared.as_ref() {
        if let Some(username) = &shared_chat.username {
            request_context
                .database
                .add_username_details(username, db::UsernameKind::Channel, shared_chat.chat_id)
                .await?;
        }
        handle_shared_chat(&request_context, &msg, shared_chat).await
    } else if let Some(shared_users) = msg.users_shared.as_ref() {
        for user in &shared_users.users {
            if let Some(username) = &user.username {
                request_context
                    .database
                    .add_username_details(username, db::UsernameKind::User, user.user_id.private_chat())
                    .await?;
            }
        }
        handle_shared_users(&request_context, &msg, shared_users).await
    } else {
        Ok(())
    }
}

#[tracing::instrument(skip(request_context, msg))]
async fn handle_shared_chat<E: Env>(
    request_context: &RequestContext<E>,
    msg: &Message,
    shared_chat: &ChatShared,
) -> Result<(), BotError> {
    let mut state = request_context.tag_creator()?;

    let Some(ref username) = shared_chat.username else {
        return Err(UserError::ChannelWithoutUsername.into());
    };
    state.linked_channel = Some(shared_chat.chat_id);
    // TODO: ensure username is saved in database
    let state = state;
    request_context
        .database
        .update_dialog_state(request_context.user.id, &DialogState::TagCreator(state.clone()))
        .await?;

    request_context
        .telegram
        .send_markdown(
            msg.chat.id,
            // TODO: better message
            Markdown::escaped(format!("https://t.me/{}", username)),
        )
        .disable_link_preview()
        .reply_markup(Keyboard::tag_creator(&state))
        .await?;
    Ok(())
}

#[tracing::instrument(skip(request_context, msg))]
async fn handle_shared_users<E: Env>(
    request_context: &RequestContext<E>,
    msg: &Message,
    shared_chat: &UsersShared,
) -> Result<(), BotError> {
    let mut state = request_context.tag_creator()?;
    let user = shared_chat.users.first().ok_or_else(|| not_found("shared user"))?;
    let Some(ref username) = user.username else {
        return Err(UserError::ChannelWithoutUsername.into());
    };
    state.linked_user = Some(user.user_id);
    // TODO: ensure username is saved in database
    let state = state;
    request_context
        .database
        .update_dialog_state(request_context.user.id, &DialogState::TagCreator(state.clone()))
        .await?;

    request_context
        .telegram
        .send_markdown(
            msg.chat.id,
            // TODO: better message
            Markdown::escaped(format!("https://t.me/{}", username)),
        )
        .disable_link_preview()
        .reply_markup(Keyboard::tag_creator(&state))
        .await?;
    Ok(())
}

fn photo_for_embedding(sizes: &[PhotoSize]) -> Option<&PhotoSize> {
    let side = embedding_models::SIMILARITY.image_size;
    sizes
        .iter()
        .filter(|p| p.width.min(p.height) >= side)
        .min_by_key(|p| p.width * p.height)
        .or_else(|| sizes.iter().max_by_key(|p| p.width * p.height))
}

#[tracing::instrument(skip(request_context, photo, msg), fields(picture_id = photo.file_unique_id))]
async fn handle_photo_message<E: Env>(
    photo: &PhotoSize,
    request_context: RequestContext<E>,
    msg: Message,
) -> Result<(), BotError> {
    let (file, _) = fetch_sticker_file(photo.file_id.clone(), &request_context.telegram).await?;
    request_context
        .services
        .edge
        .embed_picture(photo.file_unique_id.clone(), file)
        .await?;
    request_context
        .telegram
        .send_markdown(msg.chat.id, Markdown::escaped("Stickers that look like this picture:"))
        .reply_markup(Keyboard::picture(&photo.file_unique_id))
        .allow_sending_without_reply(true)
        .reply_to_message_id(msg.message_id)
        .await?;
    Ok(())
}

#[tracing::instrument(skip(request_context, sticker, msg), fields(sticker_id = sticker.file_unique_id, set_id = sticker.set_name))]
async fn handle_sticker_message<E: Env>(
    sticker: &Sticker,
    request_context: RequestContext<E>,
    msg: Message,
) -> Result<(), BotError> {
    // TODO: tell the user how many tags exist for the set/sticker already
    request_context
        .services
        .import
        .import_individual_sticker_and_queue_set(sticker.clone(), request_context.user_id())
        .await?;
    // TODO: notify user that the set can't be added
    // TODO: make return value indicate if the set is new or not -> message admin + tell user that set is new

    let sticker_id = StickerId::from(&sticker.file_unique_id);
    match request_context.dialog_state() {
        DialogState::Normal => handle_sticker_1(msg, sticker, request_context, false).await?,
        DialogState::ContinuousTag(continuous_tag) => {
            let file = request_context
                .database
                .get_sticker_file_by_sticker_id(&sticker_id)
                .await?
                .ok_or_else(|| not_found(format!("file of sticker {sticker_id}")))?;
            request_context
                .database
                .vote_on_files(
                    vec![file.id],
                    continuous_tag.add_tags,
                    continuous_tag.remove_tags,
                    request_context.user.id,
                )
                .await?;
            request_context
                .lift
                .request_recompute(request_context.telegram.env().clock().now());
            handle_sticker_1(msg, sticker, request_context, true).await?;
        }
        DialogState::StickerRecommender { positive_sticker_id, negative_sticker_id } => {
            let sticker = request_context
                .database
                .get_sticker_by_id(&sticker_id)
                .await?
                .ok_or_else(|| not_found(format!("sticker {sticker_id}")))?;
            let sticker_user = request_context
                .database
                .get_sticker_user(&sticker.id, request_context.user.id)
                .await?;
            let is_favorited = sticker_user.is_some_and(|su| su.is_favorite); // TODO: duplicated code

            request_context
                .telegram
                .send_markdown(msg.chat.id, Markdown::escaped("UwU"))
                .reply_markup(Keyboard::recommender(
                    &sticker.id,
                    &positive_sticker_id,
                    &negative_sticker_id,
                    is_favorited,
                ))
                .allow_sending_without_reply(true)
                .reply_to_message_id(msg.message_id)
                .into_future()
                .instrument(tracing::info_span!("telegram_bot_send_markdown"))
                .await?;
        }
        DialogState::TagCreator(mut tag_creator) => {
            let sticker = request_context
                .database
                .get_sticker_by_id(&sticker_id)
                .await?
                .ok_or_else(|| not_found(format!("sticker {sticker_id}")))?;

            if !tag_creator.example_sticker_id.contains(&sticker.id) {
                tag_creator.example_sticker_id.push(sticker.id.clone());
            }

            request_context
                .database
                .update_dialog_state(request_context.user.id, &DialogState::TagCreator(tag_creator.clone()))
                .await?;

            request_context
                .telegram
                .send_markdown(msg.chat.id, Markdown::escaped("UwU")) // TODO: change message
                .reply_markup(Keyboard::tag_creator_sticker(&tag_creator, &sticker))
                .allow_sending_without_reply(true)
                .reply_to_message_id(msg.message_id)
                .into_future()
                .instrument(tracing::info_span!("telegram_bot_send_markdown"))
                .await?;
        }
    }

    Ok(())
}

#[tracing::instrument(skip(request_context, msg, sticker), fields(sticker_id = sticker.file_unique_id))]
async fn handle_sticker_1<E: Env>(
    // TODO: rename
    msg: Message,
    sticker: &Sticker,
    request_context: RequestContext<E>,
    is_continuous_tag: bool,
) -> Result<(), BotError> {
    let sticker_id = StickerId::from(&sticker.file_unique_id);
    let set = request_context
        .database
        .get_sticker_set_by_sticker_id(&sticker_id)
        .await?;
    let emojis = sticker.emoji.clone().map(Emoji::new_from_string_single);
    request_context
        .telegram
        .send_markdown(
            msg.chat.id,
            if is_continuous_tag {
                Text::continuous_tag_success()
            } else {
                Text::get_sticker_text(
                    emojis,
                    set.as_ref().is_some_and(|set| set.last_fetched.is_none()),
                    request_context.is_admin(),
                    set.as_ref().map(|s| s.id.clone()),
                )
            },
        )
        .reply_markup(tagging_keyboard(&request_context, &sticker_id, is_continuous_tag).await?)
        .allow_sending_without_reply(true)
        .reply_to_message_id(msg.message_id)
        .into_future()
        .instrument(tracing::info_span!("telegram_bot_send_markdown"))
        .await?;
    Ok(())
}
