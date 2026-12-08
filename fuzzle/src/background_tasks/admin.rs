use chrono::NaiveDateTime;
use env::{Clock as _, Env};
use telegram::InlineKeyboardMarkup;
use telegram::UserId;

use crate::{
    bot::{InternalError, Telegram, TelegramExt},
    database::{Database, ModerationTask},
    message::Keyboard,
    text::{Markdown, Text},
};

pub async fn send_daily_report<E: Env>(
    database: Database,
    bot: &Telegram<E>,
    admin_id: UserId,
) -> Result<(), InternalError> {
    let counts = database.get_stats().await?;
    let stats = database.get_admin_stats().await?;
    let taggings = database.get_user_tagging_stats_24_hours().await?;

    bot.send_markdown(admin_id.private_chat(), Text::daily_report(counts, stats, taggings.clone()))
        .reply_markup(Keyboard::daily_report(taggings)?)
        .await?;

    send_moderation_tasks(database, bot, admin_id).await?;

    Ok(())
}

pub async fn send_moderation_tasks<E: Env>(
    database: Database,
    bot: &Telegram<E>,
    admin_id: UserId,
) -> Result<(), InternalError> {
    let moderation_tasks = database.get_open_moderation_tasks().await?;

    for moderation_task in moderation_tasks {
        let (text, keyboard) =
            get_moderation_task_data(moderation_task, &database, bot.env().clock().now().naive_utc()).await?;
        bot.send_markdown(admin_id.private_chat(), text)
            .reply_markup(keyboard)
            .await?;
    }

    Ok(())
}

pub async fn get_moderation_task_data(
    moderation_task: ModerationTask,
    database: &Database,
    now: NaiveDateTime,
) -> Result<(Markdown, InlineKeyboardMarkup), InternalError> {
    match moderation_task.details {
        crate::database::ModerationTaskDetails::CreateTag {
            tag_id,
            linked_channel,
            linked_user,
            category,
            example_sticker_id: _, // TODO: use this
            aliases,
            implications,
        } => {
            let user_username = if let Some(linked_user) = linked_user {
                database
                    .get_username(crate::database::UsernameKind::User, linked_user.private_chat())
                    .await?
            } else {
                None
            };
            let channel_username = if let Some(linked_channel) = linked_channel {
                database
                    .get_username(crate::database::UsernameKind::Channel, linked_channel)
                    .await?
            } else {
                None
            };
            let tag = database.get_tag_by_id(&tag_id).await?;
            Ok((
                Text::create_tag_task(&tag_id, category, &aliases, &implications, tag, now),
                // todo! add buttons to show example stickers (or inline query)
                Keyboard::create_tag_task(
                    moderation_task.completion_status,
                    moderation_task.created_by_user_id,
                    moderation_task.id,
                    user_username,
                    channel_username,
                ),
            ))
        }
        crate::database::ModerationTaskDetails::ReportStickerSet { set_id, reason: _ } => Ok((
            Text::report_sticker_set_task(),
            Keyboard::report_sticker_set_task(
                moderation_task.completion_status,
                moderation_task.created_by_user_id,
                moderation_task.id,
                &set_id,
                database
                    .get_set_ids_by_set_ids(std::slice::from_ref(&set_id))
                    .await?
                    .is_empty(),
            )?,
        )),
    }
}
