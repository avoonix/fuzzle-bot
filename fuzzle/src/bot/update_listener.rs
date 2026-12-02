use crate::bot::config::Config;
use crate::callback::callback_handler_wrapper;
use crate::database::Database;
use crate::inline::{inline_query_handler_wrapper, inline_result_handler_wrapper};
use crate::message::{list_visible_admin_commands, list_visible_user_commands, message_handler_wrapper};
use crate::qdrant::VectorDatabase;

use crate::background_tasks::{start_periodic_tasks, TagManagerService, LiftService};
use crate::services::{ExternalTelegramService, Services};
use crate::tags::TagSync;
use e621::Cutoff;
use search::EdgeIndex;
use env::{Env, RealEnv};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use teloxide::adaptors::throttle::Limits;
use teloxide::backoff::exponential_backoff_strategy;
use teloxide::net::default_reqwest_settings;
use teloxide::prelude::*;
use teloxide::types::{AllowedUpdate, ParseMode, UpdateKind};
use teloxide::update_listeners::Polling;
use tracing::{info, warn};
use url::Url;

use super::error_handler::ErrorHandler;
use super::user_meta::handle_incoming_telegram_update;
use super::{Bot, InternalError, Telegram};

#[derive(Clone)]
pub struct BotDeps<E: Env> {
    pub config: Arc<Config>,
    pub database: Database,
    pub tag_manager: TagManagerService,
    pub bot: Bot,
    pub telegram: Telegram<E>,
    pub lift: LiftService,
    pub vector_db: VectorDatabase,
    pub services: Services<E>,
}

impl<E: Env> BotDeps<E> {
    pub async fn new(config: Config, env: E, vector_db: VectorDatabase) -> Result<Self, anyhow::Error> {
        let client = default_reqwest_settings()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(60))
            .build()?;
        let bot = teloxide::Bot::with_client(config.telegram_bot_token.clone(), client)
            .set_api_url(Url::parse(&config.telegram_api_url)?)
            .parse_mode(ParseMode::MarkdownV2)
            .throttle(Limits::default());
        let telegram = Telegram::new(env.clone(), &config.telegram_api_url, &config.telegram_bot_token);
        let database = Database::new(config.db(), config.public_tag_min_votes).await?;
        let edge = EdgeIndex::open(config.edge_dir_path.as_ref().map(PathBuf::from))?;
        if edge.created() {
            database.restart_edge_backfills().await?;
        }
        let config = Arc::new(config);
        let tag_manager = TagManagerService::new(database.clone()).await?;
        tracing::info!("set up tag manager");
        let services = Services::new(config.clone(), env, database.clone(), vector_db.clone(), telegram.clone(), edge, tag_manager.clone());
        tracing::info!("set up services");
        let lift = LiftService::new(database.clone(), tag_manager.clone()).await;
        tracing::info!("set up lift");
        Ok(Self {
            config,
            database,
            tag_manager,
            bot,
            telegram,
            lift,
            vector_db,
            services,
        })
    }
}

pub async fn handle_update<E: Env>(deps: BotDeps<E>, update: Update) {
    let Some(request_context) = handle_incoming_telegram_update(update.clone(), deps).await else {
        return;
    };
    match update.kind {
        UpdateKind::Message(msg) => message_handler_wrapper(msg, request_context).await,
        UpdateKind::CallbackQuery(q) => callback_handler_wrapper(q, request_context).await,
        UpdateKind::InlineQuery(q) => inline_query_handler_wrapper(q, request_context).await,
        UpdateKind::ChosenInlineResult(r) => inline_result_handler_wrapper(r, request_context).await,
        kind => {
            tracing::error!("Unhandled update: {kind:?}");
            Ok(())
        }
    };
}

pub struct UpdateListener {
    env: RealEnv,
    deps: BotDeps<RealEnv>,
}

impl UpdateListener {
    #[tracing::instrument(name="UpdateListener::new", skip(config), err(Debug))]
    pub async fn new(config: Config) -> Result<Self, anyhow::Error> {
        let env = RealEnv::new()?;
        if config.inference_url.is_none() {
            warn!("not configured: inference service (no embeddings, no free-text search)");
        }
        if config.external_telegram_service_base_url.is_none() {
            warn!("not configured: sticker-fetcher (no discovery)");
        }
        if config.edge_dir_path.is_none() {
            warn!("not configured: Qdrant Edge (tag, emoji and vector searches on Edge answer empty)");
        }
        let vector_db = VectorDatabase::new(&config.vector_db_url).await?;
        let deps = BotDeps::new(config, env.clone(), vector_db).await?;
        Ok(Self { env, deps })
    }

    pub async fn setup_buttons(&self) -> anyhow::Result<()> {
        self.deps.bot
            .set_my_commands(list_visible_user_commands())
            .await?;
        // convert admin_telegram_user_id to i64
        self.deps.bot
            .set_my_commands(list_visible_admin_commands())
            .scope(teloxide::types::BotCommandScope::Chat {
                chat_id: self.deps.config.get_admin_user_id().into(),
            })
            .await?;
        self.deps.bot
            .set_chat_menu_button()
            .menu_button(teloxide::types::MenuButton::Commands)
            .await?;

        Ok(())
    }

    pub async fn listen(&self) -> anyhow::Result<()> {
        let deps = &self.deps;
        let tag_sync = TagSync::new(
            self.env.clone(),
            deps.database.clone(),
            deps.tag_manager.clone(),
            Cutoff {
                min_post_count: deps.config.e621_min_post_count,
                min_post_count_character: deps.config.e621_min_post_count_character,
            },
            deps.config.tag_cache(),
        );
        start_periodic_tasks(
            tag_sync,
            deps.bot.clone(),
            deps.database.clone(),
            deps.config.clone(),
            deps.vector_db.clone(),
            deps.services.clone(),
        );

        crate::web::server::setup_public_server(
            deps.config.clone(),
            deps.database.clone(),
            deps.tag_manager.clone(),
            deps.bot.clone(),
            deps.lift.clone(),
            deps.vector_db.clone(),
            deps.services.clone(),
        );

        crate::web::admin::setup_admin_server(
            deps.config.clone(),
            deps.database.clone(),
            deps.tag_manager.clone(),
            deps.bot.clone(),
            deps.lift.clone(),
            deps.vector_db.clone(),
            deps.services.clone(),
        );

        let handler: Handler<'_, _, Result<(), ()>, _> = dptree::endpoint(|update: Update, deps: BotDeps<RealEnv>| async move {
            handle_update(deps, update).await;
            Ok(())
        });

        let update_listener = Polling::builder(deps.bot.clone())
            .timeout(Duration::from_secs(30))
            .backoff_strategy(|error_count| 
                {dbg!("error count", &error_count);
                    // TODO: add metrics?
    Duration::from_secs(1_u64 << error_count.min(5)) // max 32 second backoff between attempts
            }
)
            .allowed_updates(vec![
                AllowedUpdate::Message,
                AllowedUpdate::InlineQuery,
                AllowedUpdate::ChosenInlineResult,
                AllowedUpdate::CallbackQuery,
                AllowedUpdate::MyChatMember,
            ])
            .delete_webhook()
            .await
            .build();

        info!("Listening ...");
        Dispatcher::builder(deps.bot.clone(), handler)
            .dependencies(dptree::deps![deps.clone()])
            .error_handler(ErrorHandler::new())
            .distribution_function(distribution_function)
            .worker_queue_size(621)
            .enable_ctrlc_handler()
            .build()
            .dispatch_with_listener(
                update_listener,
                LoggingErrorHandler::with_custom_text("UPDATE LISTENER ERROR"),
            )
            .await;
        Ok(())
    }
}

#[derive(Debug, Hash, PartialEq, Eq, Clone)]
struct DistributionKey(Option<ChatId>, DistributionUpdateKind);

/// each update kind gets its own queue
#[derive(Debug, Hash, PartialEq, Eq, Clone)]
enum DistributionUpdateKind {
    // StickerMessage,
    // OtherMessage,
    // InlineQuery,
    ChosenInlineResult,
    // CallbackQuery,
    Other,
}

fn distribution_function(update: &Update) -> Option<DistributionKey> {
    let chat_id = update.chat().map(|c| c.id);
    let kind = match update.kind {
        // all operations that don't depend on order can get their own queue (due to dialog state, most previous update kinds are no longer independent)
        // TODO: we can still split updates, but we need to check the exact operation and only put independent events in different queues

        // UpdateKind::Message(ref message) => {
        //     if message.sticker().is_some() {
        //         DistributionUpdateKind::StickerMessage
        //     } else {
        //         DistributionUpdateKind::OtherMessage
        //     }
        // }
        // UpdateKind::InlineQuery(..) => DistributionUpdateKind::InlineQuery,
        // UpdateKind::CallbackQuery(..) => DistributionUpdateKind::CallbackQuery,
        UpdateKind::ChosenInlineResult(..) => DistributionUpdateKind::ChosenInlineResult,
        _ => DistributionUpdateKind::Other,
    };
    Some(DistributionKey(chat_id, kind))
}
