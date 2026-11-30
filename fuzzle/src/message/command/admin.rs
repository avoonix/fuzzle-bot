use env::Env;
use crate::background_tasks::send_daily_report;
use crate::bot::{Bot, BotError, TelegramExt, InternalError, RequestContext, SendDocumentExt};
use crate::database::{export_database, Database, StickerIdStickerFileId};
use crate::message::Keyboard;
use crate::services::{ Services};
use crate::text::Markdown;
use crate::util::{Required, StickerSetId};

use flate2::read::GzEncoder;
use flate2::Compression;
use tracing::info;
use std::io::prelude::*;
use teloxide::types::{BotCommand, InputFile};

use teloxide::{prelude::*, utils::command::BotCommands};

use super::user::RegularCommand;

#[derive(BotCommands, Debug)]
#[command(rename_rule = "lowercase", description = "Admin commands")]
pub enum AdminCommand {
    #[command(description = "ADMIN ban a set (set name is case sensitive)")]
    BanSet { set_name: String },

    #[command(description = "ADMIN unban a set (set name is case sensitive)")]
    UnbanSet { set_name: String },

    #[command(description = "ADMIN get pending moderation tasks")]
    Tasks,

    #[command(description = "ADMIN ui")]
    Ui,
}

impl AdminCommand {
    #[must_use]
    pub fn list_visible() -> Vec<BotCommand> {
        [RegularCommand::bot_commands(), Self::bot_commands()].concat()
    }

    #[tracing::instrument(skip(self, msg, request_context))]
    pub async fn execute<E: Env>(
        self,
        msg: Message,
        request_context: RequestContext<E>,
    ) -> Result<(), BotError> {
        match self {
            Self::UnbanSet { set_name } => {
                let set_name = StickerSetId::from(set_name.trim());
                if set_name.is_empty() {
                    request_context.telegram.send_markdown(msg.chat.id, Markdown::escaped("missing set name"))
                        .await?;
                } else {
                    request_context.services.import.unban_sticker_set(&set_name).await?;
                    request_context.telegram.send_markdown(msg.chat.id, Markdown::escaped("unbanned set"))
                        .await?;
                }
            }
            Self::BanSet { set_name } => {
                let set_name = StickerSetId::from(set_name.trim());
                if set_name.is_empty() {
                    request_context.telegram.send_markdown(msg.chat.id, Markdown::escaped("missing set name"))
                        .await?;
                } else {
                    request_context.services.import.ban_sticker_set(&set_name).await?;
                    request_context.telegram.send_markdown(msg.chat.id, Markdown::escaped("banned set"))
                        .await?;
                }
            }
            Self::Ui => {
                request_context.telegram.send_markdown(msg.chat.id, Markdown::escaped("Log in with this button"))
                    .reply_markup(Keyboard::ui(request_context.config.domain_name.clone())?)
                    .await?;
            }
            Self::Tasks => {
                send_daily_report(request_context.database, &request_context.telegram, request_context.config.get_admin_user_id()).await?;
            }
        }

        Ok(())
    }
}
