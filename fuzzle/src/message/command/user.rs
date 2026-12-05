use env::Env;
use crate::callback::tagging_keyboard;
use crate::bot::{BotError, Telegram, TelegramExt, InternalError, RequestContext, UserError};

use crate::callback::exit_mode;
use crate::database::{export_database, Database, DialogState, Sticker, TagCreator};
use crate::message::message_handler::handle_readonly;
use crate::message::Keyboard;
use crate::tags::suggest_tags;
use crate::text::{Markdown, Text};

use flate2::{Compression, write::GzEncoder};
use itertools::Itertools;
use telegram::{KeyboardButton, KeyboardMarkup};
use telegram::{ChatId, InputFile, MessageId};
use tracing::warn;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use telegram::Message;

use super::privacy::PrivacyPolicy;
use super::{CommandError, StartParameter, parse_arg, split_command};

#[derive(Debug, Clone, Copy)]
pub enum RegularCommand {
    Settings,
    TagMe,
    ContinuousTagMode,
    StickerRecommenderMode,
    TagCreator,
    Stats,
    Export,
    ClearRecentlyUsed,
    Start { start_parameter: StartParameter },
    Help,
    Privacy,
}

impl RegularCommand {
    pub const COMMANDS: &[(&str, &str)] = &[
        ("settings", "show settings"),
        ("tagme", "get a random sticker that needs tagging"),
        ("continuoustagmode", "tag multiple stickers with the same tag"),
        ("stickerrecommendermode", "get sticker recommendations"),
        ("tagcreator", "add your own character or artist tags"),
        ("stats", "general statistics"),
        ("export", "export a list of all stickers and taggings"),
        ("clearrecentlyused", "clear recently used stickers"),
        ("start", "show welcome message"),
        ("help", "display help text"),
        ("privacy", "show privacy information"),
    ];

    pub fn parse(text: &str, bot_username: &str) -> Result<Self, CommandError> {
        let (name, args) = split_command(text, bot_username)?;
        Ok(match name {
            "settings" => Self::Settings,
            "tagme" => Self::TagMe,
            "continuoustagmode" => Self::ContinuousTagMode,
            "stickerrecommendermode" => Self::StickerRecommenderMode,
            "tagcreator" => Self::TagCreator,
            "stats" => Self::Stats,
            "export" => Self::Export,
            "clearrecentlyused" => Self::ClearRecentlyUsed,
            "start" => Self::Start { start_parameter: parse_arg(args)? },
            "help" => Self::Help,
            "privacy" => Self::Privacy,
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
            Self::Export => {
                send_database_export_to_chat(msg.chat.id, request_context.database.clone(), &request_context.telegram).await?;
            }
            Self::Privacy => {
                request_context
                    .telegram
                    .send_markdown(msg.chat.id, Text::privacy(PrivacyPolicy::Introduction))
                    .reply_markup(Keyboard::privacy(PrivacyPolicy::Introduction))
                    .await?;
            }
            Self::Help => {
                request_context
                    .telegram
                    .send_markdown(msg.chat.id, Text::get_help_text(request_context.is_admin()))
                    .reply_markup(Keyboard::make_help_keyboard())
                    .await?;
            }
            Self::Start { start_parameter } => {
                let request_context = exit_mode(request_context.clone(), false).await?;
                match start_parameter {
                    StartParameter::Blacklist => {
                        request_context
                            .telegram
                            .send_markdown(msg.chat.id, Text::blacklist())
                            .reply_markup(Keyboard::blacklist(&request_context.user.blacklist))
                            .await?;
                    }
                    StartParameter::Regular | StartParameter::Greeting => {
                        if let Some(greeting_sticker_id) =
                            request_context.config.greeting_sticker_id.clone()
                        {
                            let sticker = request_context
                                .database
                                .get_sticker_by_id(&greeting_sticker_id)
                                .await?;
                            if let Some(sticker) = sticker {
                                request_context
                                    .telegram
                                    .send_sticker(msg.chat.id, sticker.telegram_file_identifier)
                                    .disable_notification(true)
                                    .await?;
                            } else {
                                warn!("greeting sticker is not in database");
                            }
                        } else {
                            warn!("greeting sticker id is not set");
                        }
                        request_context
                            .telegram
                            .send_markdown(msg.chat.id, Text::get_start_text())
                            .reply_to_message_id(msg.message_id)
                            .allow_sending_without_reply(true)
                            .await?;
                        request_context
                            .telegram
                            .send_markdown(msg.chat.id, Text::get_main_text())
                            .reply_markup(Keyboard::make_main_keyboard())
                            .disable_notification(true)
                            .await?;
                    }
                    StartParameter::Help => {
                        request_context
                            .telegram
                            .send_markdown(
                                msg.chat.id,
                                Text::get_help_text(request_context.is_admin()),
                            )
                            .reply_markup(Keyboard::make_help_keyboard())
                            .await?;
                    }
                }
            }
            Self::Settings => {
                request_context
                    .telegram
                    .send_markdown(
                        msg.chat.id,
                        Text::get_settings_text(
                            &request_context.user.settings.clone().unwrap_or_default(),
                        ),
                    )
                    .reply_markup(Keyboard::make_settings_keyboard(
                        &request_context.user.settings.clone().unwrap_or_default(),
                    ))
                    .await?;
            }
            Self::Stats => {
                let stats = request_context.database.get_stats().await?;
                request_context
                    .telegram
                    .send_markdown(msg.chat.id, Text::general_stats(stats))
                    .disable_link_preview()
                    .reply_markup(Keyboard::general_stats())
                    .await?;
            }
            Self::TagMe => {
                let request_context = exit_mode(request_context.clone(), false).await?;
                let sticker = request_context.database.get_random_sticker_to_tag().await?;
                if let Some(sticker) = sticker {
                    send_sticker_with_tag_input(
                        sticker,
                        request_context.clone(),
                        msg.chat.id,
                        msg.message_id,
                    )
                    .await?;
                } else {
                    request_context
                        .telegram
                        .send_markdown(msg.chat.id, Markdown::escaped("No stickers to tag!"))
                        .await?;
                }
            }
            Self::ContinuousTagMode => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }

                match request_context.dialog_state() {
                DialogState::Normal
                | DialogState::StickerRecommender { .. }
                | DialogState::TagCreator { .. } => {
                    request_context
                        .telegram
                        .send_markdown(
                            msg.chat.id,
                            Markdown::escaped("Choose a tag to apply to multiple stickers"),
                        )
                        .reply_markup(Keyboard::make_continuous_tag_keyboard(false, &[], &[]))
                        .await?;
                }
                DialogState::ContinuousTag(continuous_tag) => {
                    request_context
                        .telegram
                        .send_markdown(
                            msg.chat.id,
                            Text::get_continuous_tag_mode_text(
                                continuous_tag.add_tags.as_slice(),
                                continuous_tag.remove_tags.as_slice(),
                            ),
                        )
                        .reply_markup(Keyboard::make_continuous_tag_keyboard(
                            true,
                            continuous_tag.add_tags.as_slice(),
                            continuous_tag.remove_tags.as_slice(),
                        ))
                        .await?;
                }
            }},
            Self::TagCreator => {
                if handle_readonly(&request_context, &msg).await? { return Ok(()); }

                match request_context.dialog_state() {
                DialogState::Normal
                | DialogState::StickerRecommender { .. }
                | DialogState::ContinuousTag { .. } => {
                    request_context
                        .telegram
                        .send_markdown(msg.chat.id, Markdown::escaped("Give your new tag a name"))
                        .reply_markup(Keyboard::tag_creator_initial())
                        .await?;
                }
                DialogState::TagCreator(tag_creator) => {
                    request_context
                        .telegram
                        .send_markdown(
                            msg.chat.id,
                            Markdown::escaped(format!(
                                "Creating tag: {}\nExamples: {}",
                                &tag_creator.tag_id,
                                &tag_creator.example_sticker_id.len()
                            )),
                        )
                        .reply_markup(Keyboard::tag_creator(&tag_creator))
                        .await?;
                }
            }},
            Self::StickerRecommenderMode => {
                let (positive_sticker_id, negative_sticker_id) =
                    match request_context.dialog_state() {
                        DialogState::Normal
                        | DialogState::ContinuousTag { .. }
                        | DialogState::TagCreator { .. } => {
                            request_context
                                .database
                                .update_dialog_state(
                                    request_context.user.id,
                                    &DialogState::StickerRecommender {
                                        positive_sticker_id: vec![],
                                        negative_sticker_id: vec![],
                                    },
                                )
                                .await?;
                            (vec![], vec![])
                        }
                        DialogState::StickerRecommender {
                            negative_sticker_id,
                            positive_sticker_id,
                        } => (positive_sticker_id, negative_sticker_id),
                    };

                request_context
                    .telegram
                    .send_markdown(
                        msg.chat.id,
                        Text::sticker_recommender_text(
                            positive_sticker_id.len(),
                            negative_sticker_id.len(),
                        ),
                    )
                    .reply_markup(KeyboardMarkup::new(
                        vec![
                            // TODO: move to keyboard struct
                            vec![KeyboardButton::new("/stickerrecommendermode")],
                            vec![
                                KeyboardButton::new("/random"),
                                KeyboardButton::new("/autosuggest"),
                            ],
                            vec![KeyboardButton::new("/cancel")],
                        ],
                        "Sticker Recommender Mode",
                    ))
                    .await?;
            }
            Self::ClearRecentlyUsed => {
                request_context
                    .database
                    .clear_recently_used_stickers(request_context.user.id)
                    .await?;
                request_context
                    .telegram
                    .send_markdown(
                        msg.chat.id,
                        Markdown::escaped("Cleared recently used stickers"),
                    )
                    .reply_to_message_id(msg.message_id)
                    .allow_sending_without_reply(true)
                    .await?;
            } // TODO: this kind of reply markup can be used to have users check the correctness of tags
              // quickly
              // .reply_markup(ReplyMarkup::keyboard(vec![
              //                                     vec![
              //     KeyboardButton::new("correct"),
              //     KeyboardButton::new("incorrect"),
              //                                     ],
              // ]))
        }

        Ok(())
    }
}

pub async fn send_sticker_with_tag_input<E: Env>(
    sticker: Sticker,
    request_context: RequestContext<E>,
    message_chat_id: ChatId,
    message_id: MessageId,
) -> Result<(), BotError> {
    request_context
        .telegram
        .send_sticker(message_chat_id, sticker.telegram_file_identifier)
        .reply_markup(match request_context.dialog_state() {
            DialogState::Normal | DialogState::ContinuousTag { .. } => {
                tagging_keyboard(&request_context, &sticker.id, request_context.is_continuous_tag_state()).await?
            }
            DialogState::StickerRecommender {
                positive_sticker_id,
                negative_sticker_id,
            } => {
                let sticker_user = request_context
                    .database
                    .get_sticker_user(&sticker.id, request_context.user.id)
                    .await?;
                let is_favorited = sticker_user.map_or(false, |su| su.is_favorite);

                Keyboard::recommender(
                    &sticker.id,
                    &positive_sticker_id,
                    &negative_sticker_id,
                    is_favorited,
                )
            }
            DialogState::TagCreator(tag_creator) => Keyboard::tag_creator(&tag_creator),
        })
        .reply_to_message_id(message_id)
        .allow_sending_without_reply(true)
        .await?;
    Ok(())
}

type ExportSteps = Vec<(&'static str, Instant, Option<Instant>)>;

fn export_progress(steps: &ExportSteps) -> Markdown {
    let lines = steps.iter().enumerate().map(|(i, (name, start, end))| {
        let (mark, end) = end.map_or(("⏳", Instant::now()), |end| ("✅", end));
        format!("{mark} {}/5 {name}, {} s", i + 1, (end - *start).as_secs())
    });
    Markdown::escaped(std::iter::once("Exporting…".to_owned()).chain(lines).join("\n"))
}

async fn send_export_progress<E: Env>(telegram: &Telegram<E>, chat_id: ChatId, text: Markdown) {
    if chat_id.as_user().is_some()
        && let Err(err) = telegram.send_draft_markdown(chat_id, 1, text).await
    {
        warn!("export progress draft failed: {err}");
    }
}

pub async fn send_database_export_to_chat<E: Env>(
    chat_id: ChatId,
    database: Database,
    telegram: &Telegram<E>,
) -> Result<(), BotError> {
    let steps: Arc<Mutex<ExportSteps>> = Arc::default();
    let (ticker, weak) = (telegram.clone(), Arc::downgrade(&steps));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(steps) = weak.upgrade() else { break };
            let text = export_progress(&steps.lock().unwrap_or_else(PoisonError::into_inner));
            drop(steps);
            send_export_progress(&ticker, chat_id, text).await;
        }
    });
    let progress = |name: &'static str| {
        let now = Instant::now();
        let mut steps = steps.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(last) = steps.last_mut() {
            last.2 = Some(now);
        }
        steps.push((name, now, None));
        send_export_progress(telegram, chat_id, export_progress(&steps))
    };
    let data = export_database(database, progress).await?;
    let packs = data.sets.keys().map(|pack| format!("https://t.me/addstickers/{pack}")).join("\n");
    let data = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::best());
        serde_json::to_writer(&mut gz, &data)?;
        Ok(gz.finish()?)
    })
    .await
    .map_err(anyhow::Error::from)??;
    tracing::info!("{} KiB exported", data.len() / 1024);
    progress("uploading").await;
    let export = InputFile { name: "stickers.json.gz".to_owned(), bytes: data.into() };
    match telegram
        .send_document_markdown(chat_id, export, Some(Markdown::escaped("all sticker sets, stickers, and tags")))
        .await
    {
        Err(telegram::Error::TooLarge { .. }) => return Err(UserError::ExportTooLarge.into()),
        result => result?,
    };

    let packs = InputFile { name: "sticker_sets.txt".to_owned(), bytes: packs.into() };
    telegram
        .send_document_markdown(chat_id, packs, Some(Markdown::escaped("list of all sticker pack links")))
        .await?;
    Ok(())
}
