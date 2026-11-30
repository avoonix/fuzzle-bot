use env::Env;
use std::sync::Arc;

use crate::background_tasks::{TagManagerService, LiftService};
use crate::bot::config::Config;
use crate::database::{Database, User};
use crate::fmetrics::TracedMessage;
use crate::qdrant::VectorDatabase;
use crate::services::Services;
use itertools::Itertools;
use teloxide::prelude::*;
use teloxide::types::ChatKind;
use tracing::Instrument;

use super::{Bot, BotDeps, BotError, RequestContext};

// TODO: this should be refactored; we dont need that many separate service structs
pub async fn handle_incoming_telegram_update<E: Env>(
    update: Update,
    deps: BotDeps<E>,
) -> Option<TracedMessage<RequestContext<E>>> {
    let root_span = tracing::info_span!("handle_incoming_telegram_update");
    let span = tracing::info_span!(
        parent: root_span.clone(),
        "inject_request_context",
    );
    async move {
        match get_user(
            update.clone(),
            deps.config.clone(),
            deps.database.clone(),
            deps.bot.clone(),
        )
        .await
        {
            Ok(user) => Some(TracedMessage {
                message: RequestContext {
                    bot: deps.bot,
                    telegram: deps.telegram,
                    config: deps.config,
                    database: deps.database,
                    tag_manager: deps.tag_manager,
                    user: Arc::new(user),
                    lift: deps.lift,
                    vector_db: deps.vector_db,
                    services: deps.services,
                },
                span: root_span,
            }),
            Err(err) => {
                tracing::error!("error during inject: {err}");
                None
            }
        }
    }
    .instrument(span)
    .await
}

#[tracing::instrument(skip(config, database, bot, update), err(Debug))]
async fn get_user(
    update: Update,
    config: Arc<Config>,
    database: Database,
    bot: Bot,
) -> Result<User, BotError> {
    let Some(user_id) = (match (update.from(), update.chat()) {
        (Some(user), _) => Some(user.id),
        (None, Some(chat)) => chat.id.as_user(),
        (None, None) => None,
    }) else {
        return Err(anyhow::anyhow!("user missing from telegram update").into());
    };

    get_or_create_user(user_id, config, database, bot).await
}

pub async fn get_or_create_user(
    user_id: UserId,
    config: Arc<Config>,
    database: Database,
    bot: Bot,
) -> Result<User, BotError> {
    let user = database.get_user_by_id(user_id.0 as i64).await?;
    let user = match user {
        Some(user) => user,
        None => {
            database
                .create_user(user_id.0 as i64, config.default_blacklist.clone().into())
                .await?
        }
    };

    // TODO: check if user is banned?
    Ok(user)
}
