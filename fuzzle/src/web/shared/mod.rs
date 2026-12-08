pub mod errors;
use actix_web_lab::header::{CacheControl, CacheDirective};
use std::sync::Arc;

use crate::{
    Config,
    background_tasks::{LiftService, TagManagerService},
    database::Database,
    services::Services,
};

pub struct AppState {
    pub config: Arc<Config>,
    pub database: Database,
    pub tag_manager: TagManagerService,
    pub lift_service: LiftService,
    // pub tag_worker: TagWorker,
    pub services: Services<env::RealEnv>,
}

pub const MINUTE: u32 = 60;
pub const HOUR: u32 = MINUTE * 60;
pub const DAY: u32 = HOUR * 24;

pub fn thumbnail_cache_control_header() -> CacheControl {
    CacheControl(if cfg!(debug_assertions) {
        vec![
            CacheDirective::Public,
            CacheDirective::StaleWhileRevalidate,
            CacheDirective::StaleIfError,
            CacheDirective::MaxAge(7 * DAY),
        ]
    } else {
        vec![
            CacheDirective::Public,
            CacheDirective::StaleWhileRevalidate,
            CacheDirective::StaleIfError,
            CacheDirective::MaxAge(30 * DAY),
        ]
    })
}
