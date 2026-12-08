use std::sync::Arc;
use std::time::Duration;

use tokio::time::sleep;
use tracing::Instrument;

use crate::bot::{Telegram, report_internal_error_result, report_periodic_task_error};

use crate::Config;
use crate::bot::InternalError;
use crate::database::Database;
use crate::database::Priority;
use crate::message::send_database_export_to_chat;
use crate::qdrant::VectorDatabase;
use crate::services::{EmbedStep, Services, Training};

use crate::tags::TagSync;
use env::{Env, RealEnv};

pub fn start_periodic_tasks(
    tag_sync: TagSync<RealEnv>,
    database: Database,
    config: Arc<Config>,
    vector_db: VectorDatabase,
    services: Services<env::RealEnv>,
) {
    let database_clone = database;
    let admin_id = config.get_admin_user_id();
    let config_clone = config;
    let vector_db_clone = vector_db;
    let services_clone = services;

    // TODO: make intervals and counts configurable

    let import = services_clone.import.clone();
    tokio::spawn(async move {
        loop {
            match import.fetch_step().await {
                Ok(true) => {}
                Ok(false) => sleep(Duration::from_secs(1)).await,
                Err(err) => {
                    tracing::error!("fetch job error: {err:?}");
                    sleep(Duration::from_secs(5)).await;
                }
            }
        }
    });

    if services_clone.inference.is_configured() {
        let import = services_clone.import.clone();
        tokio::spawn(async move {
            loop {
                match import.embed_step().await {
                    Ok(EmbedStep::Ran) => {}
                    Ok(EmbedStep::Idle) => sleep(Duration::from_secs(1)).await,
                    Ok(EmbedStep::Waiting) => sleep(Duration::from_mins(1)).await,
                    Err(err) => {
                        tracing::error!("embed job error: {err:?}");
                        sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        });
    }

    if services_clone.edge.index().is_configured() {
        let (model, import) = (services_clone.model.clone(), services_clone.import.clone());
        tokio::spawn(async move {
            loop {
                match model.step().await {
                    Ok(trained) if trained.moderation != Training::NotDue => {
                        if let Err(err) = import.apply_moderation().await {
                            tracing::error!("moderation error: {err:?}");
                        }
                    }
                    Ok(_) => {}
                    Err(err) => tracing::error!("model step error: {err:?}"),
                }
                sleep(Duration::from_mins(1)).await;
            }
        });
    }

    if services_clone.edge.index().is_configured() {
        let edge = services_clone.edge.clone();
        tokio::spawn(async move {
            loop {
                match edge.step().await {
                    Ok(true) => {}
                    Ok(false) => sleep(Duration::from_secs(1)).await,
                    Err(err) => {
                        tracing::error!("Edge step error: {err:?}");
                        sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        });
        let edge = services_clone.edge.clone();
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_mins(5)).await;
                report_periodic_task_error(edge.maintain().await);
            }
        });
        let edge = services_clone.edge.clone();
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_mins(1)).await;
                report_periodic_task_error(
                    edge.index()
                        .run((), |edge| edge.refresh_similar_ready())
                        .await
                        .map_err(Into::into),
                );
            }
        });
    }

    let import = services_clone.import.clone();
    tokio::spawn(async move {
        loop {
            if let Err(err) = import.schedule_step().await {
                tracing::error!("refetch scheduler error: {err:?}");
            }
            sleep(Duration::from_mins(1)).await;
        }
    });

    let database = database_clone.clone();
    let config = config_clone;
    let telegram = services_clone.bot_api.clone();
    let export_telegram = telegram.clone();
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_mins(15)).await;
            let result = update_bot_description(database.clone(), config.clone(), &telegram)
                .instrument(tracing::info_span!("periodic_update_bot_description"))
                .await;
            report_periodic_task_error(result);
        }
    });

    if services_clone.telegram.is_configured() {
        let services = services_clone;
        let database = database_clone.clone();
        tokio::spawn(async move {
            loop {
                let span = tracing::info_span!("periodic_discover_stickers");
                let wait = discover_step(&services, &database)
                    .instrument(span)
                    .await
                    .unwrap_or_else(|err| {
                        tracing::error!("periodic task error: {err:?}");
                        true
                    });
                if wait {
                    sleep(Duration::from_mins(5)).await;
                }
            }
        });
    }

    let database = database_clone.clone();
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_hours(7 * 24)).await;
            let result = send_database_export_to_chat(admin_id.private_chat(), database.clone(), &export_telegram)
                .instrument(tracing::info_span!("periodic_database_export"))
                .await;
            report_internal_error_result(result);
        }
    });

    tokio::spawn(async move {
        loop {
            if tag_sync.step().await.is_err() {
                metrics::counter!("fuzzle_e621_sync_errors_total").increment(1);
            }
            sleep(Duration::from_hours(1)).await;
        }
    });

    let database = database_clone.clone();
    let vector_db = vector_db_clone;
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_secs(10)).await;
            let span = tracing::info_span!("periodic_sticker_file_cleanup");
            let database = database.clone();
            let vector_db = vector_db.clone();
            async move {
                let result = clean_up_sticker_files(database.clone(), vector_db.clone()).await;
                report_periodic_task_error(result);
            }
            .instrument(span)
            .await;
            sleep(Duration::from_hours(23)).await;
        }
    });

    let database = database_clone;
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_hours(7 * 24)).await;
            if let Err(error) = database.vacuum().await {
                tracing::error!(%error, "weekly vacuum failed");
            }
        }
    });
}

const DISCOVERY_PAGE: usize = 100;

/// true = wait before the next page
#[tracing::instrument(skip(services, database))]
pub async fn discover_step<E: Env>(services: &Services<E>, database: &Database) -> Result<bool, InternalError> {
    let offset = database.get_discovery_offset().await?;
    let handled = match services
        .telegram
        .list_discovered_sticker_packs(offset, DISCOVERY_PAGE)
        .await
    {
        None => None,
        Some(result) => {
            for pack in &result.packs {
                let existing = database.get_sticker_set_by_id(&pack.short_name).await?;
                if existing.is_none() && !database.is_sticker_set_banned(&pack.short_name).await? {
                    services
                        .import
                        .queue_fetch(&pack.short_name, Priority::Discovery, None, pack.telegram_pack_id)
                        .await?;
                }
            }
            Some(result.packs.len())
        }
    };
    let (next, wait) = next_discovery_page(offset, handled);
    database.set_discovery_offset(next).await?;
    Ok(wait)
}

const fn next_discovery_page(offset: usize, handled: Option<usize>) -> (usize, bool) {
    match handled {
        Some(packs) => (offset + packs, packs < DISCOVERY_PAGE),
        None => (offset, true),
    }
}

#[tracing::instrument(skip(database))]
async fn clean_up_sticker_files(database: Database, vector_db: VectorDatabase) -> Result<(), InternalError> {
    let deleted_file_ids = database
        .clean_up_sticker_files_without_stickers_and_without_tags()
        .await?;
    if !deleted_file_ids.is_empty() {
        vector_db.delete_stickers(deleted_file_ids).await?;
    }
    Ok(())
}

#[tracing::instrument(skip(database, config, telegram))]
async fn update_bot_description(
    database: Database,
    config: Arc<Config>,
    telegram: &Telegram<RealEnv>,
) -> Result<(), InternalError> {
    if config.is_readonly {
        return Ok(());
    }
    let stats = database.get_stats().await?;
    let percentage_tagged = stats.tagged_stickers as f32 / stats.stickers as f32 * 100.0;
    telegram
        .set_my_short_description(format!(
            "I organize {} furry sticker sets 💚 {} taggings 💚 {} stickers ({:.1}% tagged) 💚  uwu",
            stats.sets, stats.taggings, stats.stickers, percentage_tagged
        ))
        .await?;
    telegram.set_my_description(format!("Hi, I am {} and I organize furry sticker sets!

To use me, type @{} followed some tags in any chat to find one of the {} already tagged stickers. 

If you know some stickers I might not be aware of, want to help tag the remaining {} stickers, or want to find stickers related to ones you already have, chat with me 💚", config.bot_display_name, config.telegram_bot_username.to_lowercase(), stats.tagged_stickers, stats.stickers - stats.tagged_stickers)).await?;
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_paging() {
        for (offset, handled, expected) in [
            (0, Some(DISCOVERY_PAGE), (DISCOVERY_PAGE, false)),
            (500, Some(DISCOVERY_PAGE), (600, false)),
            (500, Some(37), (537, true)),
            (500, Some(0), (500, true)),
            (500, None, (500, true)),
        ] {
            assert_eq!(next_discovery_page(offset, handled), expected, "{offset} {handled:?}");
        }
    }
}
