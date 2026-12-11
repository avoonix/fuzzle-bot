mod edge_service;
mod import_service;
mod model_service;
mod tag_feed;
mod telegram_external;
mod triage;

use std::sync::Arc;

pub use edge_service::*;
pub use import_service::*;
pub use model_service::*;
pub use tag_feed::*;
pub use telegram_external::*;
pub use triage::*;

use env::Env;

use search::EdgeIndex;

use crate::{Config, background_tasks::TagManagerService, bot::Telegram, inference::Inference};

use db::Database;

#[derive(Clone)]
pub struct Services<E: Env> {
    pub telegram: ExternalTelegramService<E>,
    pub bot_api: Telegram<E>,
    pub import: ImportService<E>,
    pub inference: Inference<E>,
    pub edge: EdgeService<E>,
    pub model: ModelService<E>,
}

impl<E: Env> Services<E> {
    pub fn new(
        config: Arc<Config>,
        env: E,
        database: Database,
        bot_api: Telegram<E>,
        edge: EdgeIndex,
        tag_manager: TagManagerService,
    ) -> Self {
        let inference = Inference::new(env.clone(), config.inference_url.as_deref());
        let model = ModelService::new(env.clone(), database.clone(), edge.clone(), inference.clone(), config.clone());
        let telegram = ExternalTelegramService::new(env.clone(), config.external_telegram_service_base_url.as_deref());
        let edge = EdgeService::new(env.clone(), database.clone(), edge, tag_manager, inference.clone());
        let import = ImportService::new(
            env,
            database,
            config,
            bot_api.clone(),
            telegram.clone(),
            inference.clone(),
            edge.clone(),
            model.clone(),
        );

        Self {
            import,
            telegram,
            bot_api,
            inference,
            edge,
            model,
        }
    }
}
