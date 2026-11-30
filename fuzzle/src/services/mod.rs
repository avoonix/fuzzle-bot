mod telegram_external;
mod sticker_service;
mod import_service;
mod similarity_service;

use std::sync::Arc;

pub use telegram_external::*;
pub use sticker_service::*;
pub use import_service::*;
pub use similarity_service::*;

use env::Env;

use crate::{Config, bot::Telegram, database::Database, inference::Inference, qdrant::VectorDatabase};

#[derive(Clone)]
pub struct Services<E: Env> {
    pub telegram: ExternalTelegramService<E>,
    pub bot_api: Telegram<E>,
    pub sticker: StickerService,
    pub import: ImportService<E>,
    pub similarity: SimilarityService<E>,
    pub inference: Inference<E>,
}

impl<E: Env> Services<E> {
    pub fn new(config: Arc<Config>, env: E, database: Database, vector_db: VectorDatabase, bot_api: Telegram<E>) -> Self {
        let telegram = ExternalTelegramService::new(env.clone(), config.external_telegram_service_base_url.as_deref());
        let inference = Inference::new(env.clone(), config.inference_url.as_deref());
        let import = ImportService::new(env, database.clone(), config.clone(), bot_api.clone(), vector_db.clone(), telegram.clone(), inference.clone());

        Self {
            // ban: BanService::new(database.clone(), import.clone(), vector_db.clone()),
            sticker: StickerService::new(database.clone()),
            similarity: SimilarityService::new(database, vector_db, import.clone()),
            import,
            telegram,
            bot_api,
            inference,
        }
    }
}
