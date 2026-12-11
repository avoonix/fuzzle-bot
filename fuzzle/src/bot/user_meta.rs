use crate::bot::config::Config;
use crate::fmetrics::TracedMessage;
use db::{Database, User};
use env::Env;
use std::sync::Arc;
use tracing::Instrument;

use telegram::{Update, UserId};

use super::{BotDeps, BotError, RequestContext};

pub async fn handle_incoming_telegram_update<E: Env>(
    update: Update,
    deps: BotDeps<E>,
    kind: &'static str,
    wait_ms: i64,
) -> Option<TracedMessage<RequestContext<E>>> {
    let root_span =
        tracing::info_span!("handle_incoming_telegram_update", update.kind = kind, update.queue_wait_ms = wait_ms);
    let span = tracing::info_span!(
        parent: root_span.clone(),
        "inject_request_context",
    );
    async move {
        match get_user(update.clone(), deps.config.clone(), deps.database.clone()).await {
            Ok(user) => Some(TracedMessage {
                message: RequestContext {
                    telegram: deps.telegram,
                    config: deps.config,
                    database: deps.database,
                    tag_manager: deps.tag_manager,
                    user: Arc::new(user),
                    lift: deps.lift,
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

#[tracing::instrument(skip(config, database, update), err(Debug))]
async fn get_user(update: Update, config: Arc<Config>, database: Database) -> Result<User, BotError> {
    let Some(user_id) = update.sender() else {
        return Err(anyhow::anyhow!("user missing from telegram update").into());
    };

    get_or_create_user(user_id, config, database).await
}

pub async fn get_or_create_user(user_id: UserId, config: Arc<Config>, database: Database) -> Result<User, BotError> {
    let user = database.get_user_by_id(user_id).await?;
    let user = match user {
        Some(user) => user,
        None => {
            database
                .create_user(user_id, config.default_blacklist.clone().into())
                .await?
        }
    };

    // TODO: check if user is banned?
    Ok(user)
}
