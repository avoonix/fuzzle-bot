use std::sync::Arc;
use std::time::Duration;

use teloxide::types::UserId;
use tokio::time::sleep;
use tracing::Instrument;

use crate::bot::Bot;
use crate::bot::report_periodic_task_error;

use crate::Config;
use crate::bot::InternalError;
use crate::database::Database;
use crate::message::send_database_export_to_chat;
use crate::qdrant::VectorDatabase;
use crate::services::ExternalTelegramService;
use crate::services::ImportService;
use crate::services::Services;
use crate::simple_bot_api;

use crate::tags::TagSync;
use env::RealEnv;

pub fn start_periodic_tasks(
    tag_sync: TagSync<RealEnv>,
    bot: Bot,
    database: Database,
    config: Arc<Config>,
    vector_db: VectorDatabase,
    services: Services,
) {
    let bot_clone = bot.clone();
    let database_clone = database;
    let admin_id = config.get_admin_user_id();
    let config_clone = config;
    let vector_db_clone = vector_db.clone();
    let services_clone = services.clone();

    // TODO: make intervals and counts configurable

    let bot = bot_clone.clone();
    let database = database_clone.clone();
    let paths = config_clone.clone();
    let vector_db = vector_db_clone.clone();
    let services = services_clone.clone();
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_mins(15)).await;
            let span = tracing::info_span!("periodic_refetch_stickers");
            let bot = bot.clone();
            let database = database.clone();
            let paths = paths.clone();
            let vector_db = vector_db.clone();
            let services = services.clone();
            async move {
                // TODO: make this configurable
                let result = refetch_stickers(
                    paths.periodic_refetch_batch_size,
                    database.clone(),
                    bot.clone(),
                    paths.clone(),
                    vector_db.clone(),
                    services.import.clone(),
                )
                .await;
                report_periodic_task_error(result);
            }
            .instrument(span)
            .await;
            // span.exit();
        }
    });

    let services = services_clone.clone();
    let database = database_clone.clone();
    tokio::spawn(async move {
        loop {
            let span = tracing::info_span!("periodic_discover_stickers");
            let wait = discover_stickers(
                services.telegram.clone(),
                database.clone(),
                services.import.clone(),
            )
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

    let bot = bot_clone;
    let database = database_clone.clone();
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_hours(7 * 24)).await;
            let span = tracing::info_span!("periodic_database_export");
            let bot = bot.clone();
            let database = database.clone();
            async move {
                let result =
                    send_database_export_to_chat(admin_id.into(), database.clone(), bot.clone())
                        .await;
                report_periodic_task_error(result);
            }
            .instrument(span)
            .await;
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
    let vector_db = vector_db_clone.clone();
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

    let database = database_clone.clone();
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_hours(7 * 24)).await;
            database.vacuum().await;
        }
    });
}

const DISCOVERY_PAGE: usize = 100;

#[tracing::instrument(skip(tg_service, importer, database))]
async fn discover_stickers(
    tg_service: ExternalTelegramService,
    database: Database,
    importer: ImportService,
) -> Result<bool, InternalError> {
    let offset = database.get_discovery_offset().await?;
    let handled = match tg_service
        .list_discovered_sticker_packs(offset, DISCOVERY_PAGE)
        .await
    {
        None => None,
        Some(result) => {
            let mut new_packs = vec![];
            for pack in &result.packs {
                let existing = database.get_sticker_set_by_id(&pack.short_name).await?;
                if existing.is_none() && !database.is_sticker_set_banned(&pack.short_name).await? {
                    new_packs.push(pack);
                }
            }
            if !new_packs.is_empty() && importer.is_busy() {
                tracing::info!("importer is busy, skipping import");
                None
            } else {
                for pack in &new_packs {
                    importer
                        .queue_sticker_set_import(
                            &pack.short_name,
                            false,
                            None,
                            pack.telegram_pack_id,
                        )
                        .await;
                }
                Some(result.packs.len())
            }
        }
    };
    let (next, wait) = next_discovery_page(offset, handled);
    database.set_discovery_offset(next).await?;
    Ok(wait)
}

fn next_discovery_page(offset: usize, handled: Option<usize>) -> (usize, bool) {
    match handled {
        Some(packs) => (offset + packs, packs < DISCOVERY_PAGE),
        None => (offset, true),
    }
}

#[tracing::instrument(skip(database))]
async fn clean_up_sticker_files(
    database: Database,
    vector_db: VectorDatabase,
) -> Result<(), InternalError> {
    let deleted_file_ids = database
        .clean_up_sticker_files_without_stickers_and_without_tags()
        .await?;
    if !deleted_file_ids.is_empty() {
        vector_db.delete_stickers(deleted_file_ids).await?;
    }
    Ok(())
}

#[tracing::instrument(skip(database, bot, config, vector_db, importer))]
async fn refetch_stickers(
    count: u64,
    database: Database,
    bot: Bot,
    config: Arc<Config>,
    vector_db: VectorDatabase,
    importer: ImportService,
) -> Result<(), InternalError> {
    if config.is_readonly {
        return Ok(());
    }
    let set_names = database
        .get_n_least_recently_fetched_set_ids(count as i64)
        .await?;
    if importer.is_busy() {
        return Ok(());
    }
    for (i, set_id) in set_names.into_iter().enumerate() {
        importer
            .queue_sticker_set_import(&set_id, false, None, None)
            .await;
    }
    let stats = database.get_stats().await?;
    let percentage_tagged = stats.tagged_stickers as f32 / stats.stickers as f32 * 100.0;
    simple_bot_api::set_my_short_description(
        &config.telegram_bot_token, &format!("I organize {} furry sticker sets 💚 {} taggings 💚 {} stickers ({:.1}% tagged) 💚  uwu", stats.sets, stats.taggings, stats.stickers, percentage_tagged)).await?;
    simple_bot_api::set_my_description(
        &config.telegram_bot_token, &format!("Hi, I am {} and I organize furry sticker sets!

To use me, type @{} followed some tags in any chat to find one of the {} already tagged stickers. 

If you know some stickers I might not be aware of, want to help tag the remaining {} stickers, or want to find stickers related to ones you already have, chat with me 💚", &config.bot_display_name, &config.telegram_bot_username.to_lowercase(), stats.tagged_stickers, stats.stickers - stats.tagged_stickers)).await?;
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
            assert_eq!(
                next_discovery_page(offset, handled),
                expected,
                "{offset} {handled:?}"
            );
        }
    }
}
