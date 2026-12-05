mod telegram_external;
mod sticker_service;
mod import_service;
mod similarity_service;
mod edge_service;
mod model_service;
mod triage;
mod tag_feed;

use std::sync::Arc;

pub use telegram_external::*;
pub use sticker_service::*;
pub use import_service::*;
pub use similarity_service::*;
pub use edge_service::*;
pub use model_service::*;
pub use triage::*;
pub use tag_feed::*;

use env::Env;

use search::EdgeIndex;

use crate::{Config, background_tasks::TagManagerService, bot::Telegram, database::Database, inference::Inference, qdrant::VectorDatabase};

#[derive(Clone)]
pub struct Services<E: Env> {
    pub telegram: ExternalTelegramService<E>,
    pub bot_api: Telegram<E>,
    pub sticker: StickerService,
    pub import: ImportService<E>,
    pub similarity: SimilarityService<E>,
    pub inference: Inference<E>,
    pub edge: EdgeService<E>,
    pub model: ModelService<E>,
}

impl<E: Env> Services<E> {
    pub fn new(
        config: Arc<Config>,
        env: E,
        database: Database,
        vector_db: VectorDatabase,
        bot_api: Telegram<E>,
        edge: EdgeIndex,
        tag_manager: TagManagerService,
    ) -> Self {
        let model = ModelService::new(env.clone(), database.clone(), edge.clone(), config.clone());
        let edge = EdgeService::new(env.clone(), database.clone(), edge, tag_manager);
        let telegram = ExternalTelegramService::new(env.clone(), config.external_telegram_service_base_url.as_deref());
        let inference = Inference::new(env.clone(), config.inference_url.as_deref(), crate::fmetrics::trace_headers);
        let import = ImportService::new(env, database.clone(), config.clone(), bot_api.clone(), vector_db.clone(), telegram.clone(), inference.clone(), edge.clone(), model.clone());

        Self {
            // ban: BanService::new(database.clone(), import.clone(), vector_db.clone()),
            sticker: StickerService::new(database.clone()),
            similarity: SimilarityService::new(database, vector_db, import.clone()),
            import,
            telegram,
            bot_api,
            inference,
            edge,
            model,
        }
    }
}
