use crate::background_tasks::send_daily_report;
use crate::bot::{BotError, RequestContext, TelegramExt};
use crate::message::Keyboard;
use crate::text::Markdown;
use db::BanReason;
use db::StickerSetId;
use env::Env;

use telegram::Message;

use super::{CommandError, split_command};

#[derive(Debug)]
pub enum AdminCommand {
    BanSet { set_name: String },
    UnbanSet { set_name: String },
    Tasks,
    Ui,
    Dedupe,
}

impl AdminCommand {
    pub const COMMANDS: &[(&str, &str)] = &[
        ("banset", "ADMIN ban a set (set name is case sensitive)"),
        ("unbanset", "ADMIN unban a set (set name is case sensitive)"),
        ("tasks", "ADMIN get pending moderation tasks"),
        ("ui", "ADMIN ui"),
        ("dedupe", "ADMIN restart the duplicate pass over every static sticker"),
    ];

    pub fn parse(text: &str, bot_username: &str) -> Result<Self, CommandError> {
        let (name, args) = split_command(text, bot_username)?;
        Ok(match name {
            "banset" => Self::BanSet { set_name: args.to_string() },
            "unbanset" => Self::UnbanSet { set_name: args.to_string() },
            "tasks" => Self::Tasks,
            "ui" => Self::Ui,
            "dedupe" => Self::Dedupe,
            _ => return Err(CommandError::Unknown(name.to_string())),
        })
    }

    #[tracing::instrument(skip(self, msg, request_context))]
    pub async fn execute<E: Env>(self, msg: Message, request_context: RequestContext<E>) -> Result<(), BotError> {
        match self {
            Self::UnbanSet { set_name } => {
                let set_name = StickerSetId::from(set_name.trim());
                if set_name.is_empty() {
                    request_context
                        .telegram
                        .send_markdown(msg.chat.id, Markdown::escaped("missing set name"))
                        .await?;
                } else {
                    request_context.services.import.unban_sticker_set(&set_name).await?;
                    request_context
                        .telegram
                        .send_markdown(msg.chat.id, Markdown::escaped("unbanned set"))
                        .await?;
                }
            }
            Self::BanSet { set_name } => {
                let set_name = StickerSetId::from(set_name.trim());
                if set_name.is_empty() {
                    request_context
                        .telegram
                        .send_markdown(msg.chat.id, Markdown::escaped("missing set name"))
                        .await?;
                } else {
                    request_context
                        .services
                        .import
                        .ban_sticker_set(&set_name, BanReason::Manual)
                        .await?;
                    request_context
                        .telegram
                        .send_markdown(msg.chat.id, Markdown::escaped("banned set"))
                        .await?;
                }
            }
            Self::Ui => {
                request_context
                    .telegram
                    .send_markdown(msg.chat.id, Markdown::escaped("Log in with this button"))
                    .reply_markup(Keyboard::ui(request_context.config.domain_name.clone())?)
                    .await?;
            }
            Self::Dedupe => {
                let files = request_context.services.import.restart_dedupe_pass().await?;
                request_context
                    .telegram
                    .send_markdown(
                        msg.chat.id,
                        Markdown::escaped(format!("Dedupe pass restarted ({files} static files)")),
                    )
                    .await?;
            }
            Self::Tasks => {
                send_daily_report(
                    request_context.database,
                    &request_context.telegram,
                    request_context.config.get_admin_user_id(),
                )
                .await?;
            }
        }

        Ok(())
    }
}
