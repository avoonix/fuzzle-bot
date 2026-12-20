use crate::background_tasks::{LiftService, TagManagerService, start_periodic_tasks};
use crate::bot::InternalError;
use crate::bot::config::Config;
use crate::callback::CallbackData;
use crate::callback::{callback_handler, show_error as show_callback_error};
use crate::inline::{inline_query_handler, inline_result_handler, show_inline_query_error};
use crate::message::{list_visible_admin_commands, list_visible_user_commands, message_handler, show_message_error};
use crate::services::Services;
use crate::tags::TagSync;
use chrono::TimeDelta;
use db::{Database, NewUpdate, Random, StoredUpdate};
use e621::Cutoff;
use env::{Clock as _, Env, RealEnv, Rng as _};
use search::EdgeIndex;

use serde::Deserialize;
use std::collections::BTreeMap;
use std::future::IntoFuture as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use telegram::{Update, UpdateKind, User, UserId};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Notify, watch};
use tokio::task::{JoinHandle, JoinSet};
use tracing::{Instrument as _, info, warn};

use super::user_meta::handle_incoming_telegram_update;
use super::{Telegram, run_handler};
use crate::fmetrics::TracedMessage;

#[derive(Clone)]
pub struct BotDeps<E: Env> {
    pub config: Arc<Config>,
    pub database: Database,
    pub tag_manager: TagManagerService,
    pub telegram: Telegram<E>,
    pub lift: LiftService,
    pub services: Services<E>,
}

impl<E: Env> BotDeps<E> {
    pub async fn new(config: Config, env: E) -> Result<Self, anyhow::Error> {
        let telegram = Telegram::new(env.clone(), &config.telegram_api_url, &config.telegram_bot_token);
        let random: Random = Arc::new({
            let env = env.clone();
            move || env.rng().next_u64()
        });
        let current_models: Vec<&'static str> = crate::embedding_models::edge_models().map(|model| model.id).collect();
        let mut database = Database::with_pool_size(
            config.db(),
            config.public_tag_min_votes,
            config.db_pool_size,
            Some(random),
            &current_models,
        )
        .await?;
        database.set_model_votes(config.tag_model_votes, config.tag_model_sure_no_votes);
        database.set_trust_weighting(config.user_trust_weighting);
        database.set_rescore_model(crate::embedding_models::SIGLIP2_SO400M.id);
        let edge = EdgeIndex::open(config.edge_dir_path.as_ref().map(PathBuf::from))?;
        if edge.created() {
            database.restart_edge_backfills().await?;
        }
        let config = Arc::new(config);
        let tag_manager = TagManagerService::new(database.clone()).await?;
        tracing::info!("set up tag manager");
        let services =
            Services::new(config.clone(), env, database.clone(), telegram.clone(), edge, tag_manager.clone());
        tracing::info!("set up services");
        let lift = LiftService::new(database.clone(), telegram.env().clock().now());
        tracing::info!("set up lift");
        Ok(Self {
            config,
            database,
            tag_manager,
            telegram,
            lift,
            services,
        })
    }
}

async fn handle_update<E: Env>(deps: BotDeps<E>, update: Update, kind: &'static str, wait_ms: i64) {
    let Some(TracedMessage { message: context, span: parent }) =
        handle_incoming_telegram_update(update.clone(), deps, kind, wait_ms).await
    else {
        return;
    };
    match update.kind {
        UpdateKind::Message(msg) => {
            let span = tracing::info_span!(parent: &parent, "message_handler");
            let handler = message_handler(msg.clone(), context.clone());
            run_handler(span, handler, |error| show_message_error(msg, context, error)).await;
        }
        UpdateKind::CallbackQuery(q) => {
            store_username(&context.database, &q.from, &parent);
            let span = tracing::info_span!(parent: &parent, "callback_handler");
            let handler = callback_handler(q.clone(), context.clone());
            run_handler(span, handler, |error| show_callback_error(q, context, error)).await;
        }
        UpdateKind::InlineQuery(q) => {
            store_username(&context.database, &q.from, &parent);
            let span = tracing::info_span!(parent: &parent, "inline_query_handler");
            let handler = inline_query_handler(q.clone(), context.clone());
            run_handler(span, handler, |error| show_inline_query_error(q, context, error)).await;
        }
        UpdateKind::ChosenInlineResult(r) => {
            let span = tracing::info_span!(parent: &parent, "inline_result_handler");
            let handler = async { Ok(inline_result_handler(r, context).await?) };
            run_handler(span, handler, |_| async { Ok(()) }).await;
        }
    }
}

fn store_username(database: &Database, user: &User, parent: &tracing::Span) {
    let Some(username) = user.username.clone() else {
        return;
    };
    let (database, chat) = (database.clone(), user.id.private_chat());
    tokio::spawn(
        async move {
            if let Err(error) = database
                .add_username_details(&username, db::UsernameKind::User, chat)
                .await
            {
                warn!(?error, "storing a username failed");
            }
        }
        .instrument(tracing::info_span!(parent: parent, "store_username")),
    );
}

const CALLBACK: i64 = 1;
const INLINE_QUERY: i64 = 2;
const STALE_INLINE_QUERY: TimeDelta = TimeDelta::seconds(15);

const fn kind_label(kind: i64) -> &'static str {
    match kind {
        0 => "message",
        CALLBACK => "callback",
        INLINE_QUERY => "inline_query",
        _ => "chosen_result",
    }
}

fn classify(update: &Update) -> (i64, String) {
    match &update.kind {
        UpdateKind::Message(_) => (0, String::new()),
        UpdateKind::CallbackQuery(q) => {
            let replaceable = q
                .data
                .clone()
                .and_then(|data| CallbackData::try_from(data).ok())
                .is_some_and(|data| data.replaceable());
            let key = match (&q.inline_message_id, &q.message) {
                _ if !replaceable => String::new(),
                (Some(id), _) => format!("i{id}"),
                (None, Some(message)) => format!("m{}:{}", message.chat.id.0, message.message_id.0),
                (None, None) => String::new(),
            };
            (CALLBACK, key)
        }
        UpdateKind::InlineQuery(_) => (INLINE_QUERY, "q".to_owned()),
        UpdateKind::ChosenInlineResult(_) => (3, String::new()),
    }
}

#[derive(Deserialize)]
struct UpdateId {
    update_id: i64,
}

struct Queue {
    running: tokio::sync::Mutex<BTreeMap<UserId, Option<Arc<Notify>>>>,
    wake: Notify,
    stopped: AtomicBool,
    busy: watch::Sender<usize>,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn work<E: Env>(deps: BotDeps<E>, queue: Arc<Queue>) {
    while !queue.stopped.load(Ordering::Relaxed) {
        queue.busy.send_modify(|busy| *busy += 1);
        let mut cancel = None;
        let picked = {
            let mut running = queue.running.lock().await;
            let picked = deps.database.pick_update(running.keys().copied().collect()).await;
            if let Ok(Some(update)) = &picked {
                cancel = (update.kind == INLINE_QUERY).then(|| Arc::new(Notify::new()));
                running.insert(update.sender, cancel.clone());
            }
            picked
        };
        let update = match picked {
            Ok(Some(update)) => update,
            Ok(None) | Err(_) => {
                if let Err(error) = picked {
                    tracing::error!(%error, "picking an update failed");
                }
                queue.busy.send_modify(|busy| *busy -= 1);
                queue.wake.notified().await;
                continue;
            }
        };
        queue.wake.notify_one();
        let sender = update.sender;
        run(&deps, update, cancel).await;
        queue.running.lock().await.remove(&sender);
        queue.busy.send_modify(|busy| *busy -= 1);
    }
}

fn count_dropped(update_id: i64, reason: &'static str) {
    metrics::counter!("fuzzle_updates_dropped_total", "reason" => reason).increment(1);
    tracing::debug!(update.id = update_id, reason, "update dropped");
}

async fn run<E: Env>(deps: &BotDeps<E>, stored: StoredUpdate, cancel: Option<Arc<Notify>>) {
    let clock = deps.telegram.env().clock();
    let now = || clock.now().naive_utc();
    let waited = now() - stored.stored_at;
    if stored.kind == INLINE_QUERY && waited > STALE_INLINE_QUERY {
        count_dropped(stored.update_id, "stale");
        return;
    }
    let update = match serde_json::from_str::<Update>(&stored.body) {
        Ok(update) => update,
        Err(error) => {
            tracing::error!(update.id = stored.update_id, %error, "a stored update doesn't parse");
            return;
        }
    };
    let kind = kind_label(stored.kind);
    tracing::debug!(update.id = stored.update_id, sender = %stored.sender, "update started");
    let mut task = AbortOnDrop(tokio::spawn(handle_update(deps.clone(), update, kind, waited.num_milliseconds())));
    let dropped = match cancel {
        None => {
            _ = (&mut task.0).await;
            None
        }
        Some(cancel) => tokio::select! {
            biased;
            _ = &mut task.0 => None,
            () = cancel.notified() => Some("cancelled"),
            () = clock.sleep_until((stored.stored_at + STALE_INLINE_QUERY).and_utc()) => Some("stale"),
        },
    };
    drop(task);
    if let Some(reason) = dropped {
        count_dropped(stored.update_id, reason);
        return;
    }
    metrics::histogram!("fuzzle_update_duration_seconds", "kind" => kind)
        .record((now() - stored.stored_at).as_seconds_f64());
    tracing::debug!(update.id = stored.update_id, sender = %stored.sender, "update handled");
}

pub struct Poller<E: Env> {
    deps: BotDeps<E>,
    offset: Option<i64>,
    queue: Arc<Queue>,
    _workers: JoinSet<()>,
}

impl<E: Env> Poller<E> {
    pub fn new(deps: BotDeps<E>) -> Self {
        let queue = Arc::new(Queue {
            running: tokio::sync::Mutex::default(),
            wake: Notify::new(),
            stopped: AtomicBool::new(false),
            busy: watch::Sender::new(0),
        });
        let mut workers = JoinSet::new();
        for _ in 0..deps.config.update_workers {
            workers.spawn(work(deps.clone(), queue.clone()));
        }
        Self {
            deps,
            offset: None,
            queue,
            _workers: workers,
        }
    }

    pub async fn poll(&mut self, timeout: u32) -> Result<(), InternalError> {
        let offset = match self.offset {
            Some(offset) => offset,
            None => self.deps.database.update_offset().await?,
        };
        let span = tracing::info_span!("get_updates", custom.keep_trace = "false");
        let updates = self
            .deps
            .telegram
            .get_updates(offset, timeout)
            .into_future()
            .instrument(span)
            .await?;
        let mut next = offset;
        let mut rows = vec![];
        let mut inline_senders = vec![];
        for raw in updates {
            match serde_json::from_str::<Update>(raw.get()) {
                Ok(update) => {
                    next = next.max(update.update_id + 1);
                    let Some(sender) = update.sender() else {
                        tracing::error!("update {} has no sender", update.update_id);
                        continue;
                    };
                    let (kind, replace_key) = classify(&update);
                    if kind == INLINE_QUERY {
                        inline_senders.push(sender);
                    }
                    rows.push(NewUpdate {
                        update_id: update.update_id,
                        sender,
                        replace_key,
                        kind,
                        body: raw.get().to_owned(),
                    });
                }
                Err(err) => {
                    let id = serde_json::from_str::<UpdateId>(raw.get()).map_or(0, |id| id.update_id);
                    next = next.max(id + 1);
                    tracing::error!("unhandled update {id}: {err}");
                }
            }
        }
        if next > offset {
            let now = self.deps.telegram.env().clock().now().naive_utc();
            let running = self.queue.running.lock().await;
            let replaced = self.deps.database.store_updates(rows, next, now).await?;
            for sender in inline_senders {
                if let Some(Some(cancel)) = running.get(&sender) {
                    cancel.notify_one();
                }
            }
            drop(running);
            self.queue.wake.notify_one();
            for update in replaced {
                self.drop_replaced(update);
            }
        }
        self.offset = Some(next);
        Ok(())
    }

    fn drop_replaced(&self, update: StoredUpdate) {
        count_dropped(update.update_id, "replaced");
        if let Ok(Update { kind: UpdateKind::CallbackQuery(q), .. }) = serde_json::from_str(&update.body) {
            let telegram = self.deps.telegram.clone();
            tokio::spawn(async move {
                if let Err(error) = telegram.answer_callback_query(&q.id).await {
                    tracing::warn!(%error, "answering a replaced tap failed");
                }
            });
        }
    }

    pub async fn confirm(&self) -> Result<(), telegram::TelegramError> {
        match self.offset {
            Some(offset) => self.deps.telegram.get_updates(offset, 0).await.map(drop),
            None => Ok(()),
        }
    }

    pub fn stop(&self) {
        self.queue.stopped.store(true, Ordering::Relaxed);
    }

    pub async fn idle(&self) {
        _ = self.queue.busy.subscribe().wait_for(|busy| *busy == 0).await;
    }
}

pub struct UpdateListener {
    env: RealEnv,
    deps: BotDeps<RealEnv>,
}

impl UpdateListener {
    #[tracing::instrument(name = "UpdateListener::new", skip(config), err(Debug))]
    pub async fn new(config: Config) -> Result<Self, anyhow::Error> {
        let env = RealEnv::new(crate::fmetrics::trace_headers)?;
        if config.inference_url.is_none() {
            warn!("not configured: inference service (no embeddings, no free-text search)");
        }
        if config.external_telegram_service_base_url.is_none() {
            warn!("not configured: sticker-fetcher (no discovery)");
        }
        if config.edge_dir_path.is_none() {
            warn!("not configured: Qdrant Edge (tag, emoji and vector searches on Edge answer empty)");
        }
        let deps = BotDeps::new(config, env.clone()).await?;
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
        start_periodic_tasks(tag_sync, deps.database.clone(), deps.config.clone(), deps.services.clone());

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
        poller.stop();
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
