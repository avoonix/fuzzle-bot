use crate::services::Services;
use crate::web::shared::AppState;
use actix_web::{App, HttpServer, middleware, web, web::route};
use std::sync::Arc;

use crate::{
    Config,
    background_tasks::{LiftService, TagManagerService},
    web::server::page,
};

use db::Database;

use super::service;

pub fn setup_public_server(
    config: Arc<Config>,
    database: Database,
    tag_manager: TagManagerService,
    lift_service: LiftService,
    services: Services<env::RealEnv>,
) {
    tokio::spawn(async move {
        let addr = config.http_listen_address.clone();
        tracing::info!("listening on http://{}", addr);
        HttpServer::new(move || {
            App::new()
                .wrap(tracing_actix_web::TracingLogger::default())
                .app_data(web::Data::new(AppState {
                    config: config.clone(),
                    database: database.clone(),
                    tag_manager: tag_manager.clone(),
                    lift_service: lift_service.clone(),
                    services: services.clone(),
                }))
                .service(service::favicon)
                .service(service::asset_folder)
                .service(service::sticker_files)
                .service(service::sticker_set_thumbnail)
                .service(service::sticker_comparison_thumbnail)
                .service(page::index)
                .service(page::search_tags)
                .service(page::sticker_set)
                .service(page::sticker_page)
                .service(page::tag_page)
                .service(page::emoji_page)
                .service(page::sticker_set_timeline_page)
                .service(page::sticker_timeline_page)
                .service(page::emojis_page)
                .service(page::set_timeline_page)
                .service(page::tags_page)
                .service(
                    web::scope("/fragment")
                        .wrap(middleware::DefaultHeaders::new().add(("X-Robots-Tag", "noindex")))
                        .service(page::sticker_timeline_page_fragment)
                        .service(page::emojis_page_fragment)
                        .service(page::set_timeline_page_fragment)
                        .service(page::tags_page_fragment),
                )
                .default_service(route().to(page::not_found))
                .wrap(middleware::Compress::default())
        })
        .bind(addr)
        .expect("address not to be in use")
        .run()
        .await
        .expect("server not to die");
    });
}
