use crate::bot::config::Config;
use crate::callback::callback_handler_wrapper;
use crate::database::{Database, Random};
use crate::inline::{inline_query_handler_wrapper, inline_result_handler_wrapper};
use crate::message::{list_visible_admin_commands, list_visible_user_commands, message_handler_wrapper};
use crate::qdrant::VectorDatabase;

use crate::background_tasks::{LiftService, TagManagerService, start_periodic_tasks};
use crate::services::Services;
use crate::tags::TagSync;
use e621::Cutoff;
use env::{Clock as _, Env, RealEnv, Rng as _};
use search::EdgeIndex;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use telegram::{Update, UpdateKind, UserId};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::{info, warn};

use super::Telegram;
use super::user_meta::handle_incoming_telegram_update;

#[derive(Clone)]
pub struct BotDeps<E: Env> {
    pub config: Arc<Config>,
    pub database: Database,
    pub tag_manager: TagManagerService,
    pub telegram: Telegram<E>,
    pub lift: LiftService,
    pub vector_db: VectorDatabase,
    pub services: Services<E>,
}

impl<E: Env> BotDeps<E> {
    pub async fn new(config: Config, env: E, vector_db: VectorDatabase) -> Result<Self, anyhow::Error> {
        let telegram = Telegram::new(env.clone(), &config.telegram_api_url, &config.telegram_bot_token);
        let random: Random = Arc::new({
            let env = env.clone();
            move || env.rng().next_u64()
        });
        let mut database =
            Database::with_pool_size(config.db(), config.public_tag_min_votes, config.db_pool_size, Some(random))
                .await?;
        database.set_model_votes(config.tag_model_votes, config.tag_model_sure_no_votes);
        let edge = EdgeIndex::open(config.edge_dir_path.as_ref().map(PathBuf::from))?;
        if edge.created() {
            database.restart_edge_backfills().await?;
        }
        let config = Arc::new(config);
        let tag_manager = TagManagerService::new(database.clone()).await?;
        tracing::info!("set up tag manager");
        let services = Services::new(
            config.clone(),
            env,
            database.clone(),
            vector_db.clone(),
            telegram.clone(),
            edge,
            tag_manager.clone(),
        );
        tracing::info!("set up services");
        let lift = LiftService::new(database.clone(), telegram.env().clock().now());
        tracing::info!("set up lift");
        Ok(Self {
            config,
            database,
            tag_manager,
            telegram,
            lift,
            vector_db,
            services,
        })
    }
}

async fn handle_update<E: Env>(deps: BotDeps<E>, update: Update) {
    let Some(request_context) = handle_incoming_telegram_update(update.clone(), deps).await else {
        return;
    };
    match update.kind {
        UpdateKind::Message(msg) => message_handler_wrapper(msg, request_context).await,
        UpdateKind::CallbackQuery(q) => callback_handler_wrapper(q, request_context).await,
        UpdateKind::InlineQuery(q) => inline_query_handler_wrapper(q, request_context).await,
        UpdateKind::ChosenInlineResult(r) => inline_result_handler_wrapper(r, request_context).await,
    };
}

pub struct Poller<E: Env> {
    deps: BotDeps<E>,
    offset: i64,
    queues: Arc<Mutex<HashMap<Option<UserId>, VecDeque<Update>>>>,
    pending: Arc<watch::Sender<usize>>,
}

impl<E: Env> Poller<E> {
    pub fn new(deps: BotDeps<E>) -> Self {
        Self {
            deps,
            offset: 0,
            queues: Arc::default(),
            pending: Arc::new(watch::Sender::new(0)),
        }
    }

    pub async fn poll(&mut self, timeout: u32) -> Result<(), telegram::TelegramError> {
        for update in self.deps.telegram.get_updates(self.offset, timeout).await? {
            let id = update["update_id"].as_i64().unwrap_or_default();
            self.offset = self.offset.max(id + 1);
            match serde_json::from_value::<Update>(update) {
                Ok(update) => self.dispatch(update),
                Err(err) => tracing::error!("unhandled update {id}: {err}"),
            }
        }
        Ok(())
    }

    pub async fn confirm(&self) -> Result<(), telegram::TelegramError> {
        self.deps.telegram.get_updates(self.offset, 0).await.map(drop)
    }

    pub async fn idle(&self) {
        _ = self.pending.subscribe().wait_for(|pending| *pending == 0).await;
    }

    fn dispatch(&self, update: Update) {
        self.pending.send_modify(|pending| *pending += 1);
        let sender = update.from().map(|user| user.id);
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(queue) = queues.get_mut(&sender) {
            queue.push_back(update);
            return;
        }
        queues.insert(sender, VecDeque::from([update]));
        drop(queues);
        let (deps, queues, pending) = (self.deps.clone(), self.queues.clone(), self.pending.clone());
        tokio::spawn(async move {
            loop {
                let next = {
                    let mut queues = queues.lock().unwrap_or_else(PoisonError::into_inner);
                    let next = queues.get_mut(&sender).and_then(VecDeque::pop_front);
                    if next.is_none() {
                        queues.remove(&sender);
                    }
                    next
                };
                let Some(update) = next else { return };
                _ = tokio::spawn(handle_update(deps.clone(), update)).await;
                pending.send_modify(|pending| *pending -= 1);
            }
        });
    }
}

pub struct UpdateListener {
    env: RealEnv,
    deps: BotDeps<RealEnv>,
}

impl UpdateListener {
    #[tracing::instrument(name = "UpdateListener::new", skip(config), err(Debug))]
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
        self.deps.telegram.set_my_commands(list_visible_user_commands()).await?;
        self.deps
            .telegram
            .set_my_commands(list_visible_admin_commands())
            .scope(telegram::BotCommandScope::Chat {
                chat_id: self.deps.config.get_admin_user_id().private_chat(),
            })
            .await?;
        self.deps
            .telegram
            .set_chat_menu_button(telegram::MenuButton::Commands)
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
            deps.database.clone(),
            deps.config.clone(),
            deps.vector_db.clone(),
            deps.services.clone(),
        );

        crate::web::server::setup_public_server(
            deps.config.clone(),
            deps.database.clone(),
            deps.tag_manager.clone(),
            deps.lift.clone(),
            deps.services.clone(),
        );

        crate::web::admin::setup_admin_server(
            deps.config.clone(),
            deps.database.clone(),
            deps.tag_manager.clone(),
            deps.lift.clone(),
            deps.services.clone(),
        );

        deps.telegram.delete_webhook().await?;
        let mut poller = Poller::new(deps.clone());
        let mut terminate = signal(SignalKind::terminate())?;
        let poll = async {
            let mut errors = 0;
            loop {
                match poller.poll(30).await {
                    Ok(()) => errors = 0,
                    Err(err) => {
                        warn!("polling failed: {err}");
                        tokio::time::sleep(Duration::from_secs(1 << errors.min(5))).await;
                        errors += 1;
                    }
                }
            }
        };
        info!("Listening ...");
        tokio::select! {
            _ = terminate.recv() => info!("SIGTERM, stopping"),
            _ = tokio::signal::ctrl_c() => info!("SIGINT, stopping"),
            () = poll => {}
        }
        if tokio::time::timeout(Duration::from_secs(8), poller.idle())
            .await
            .is_err()
        {
            warn!("handlers still running at shutdown");
        }
        poller.confirm().await?;
        Ok(())
    }
}
