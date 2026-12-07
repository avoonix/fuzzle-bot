mod edge;
mod export;
mod job;
mod moderation;
mod moderation_task;
mod stats;
mod sticker;
mod sticker_set;
mod sticker_tagging;
mod tag;
mod tag_model;
mod tag_tables;
mod triage;
mod user;
mod username;

use std::any::Any;
use std::{path::PathBuf, time::Duration};

use deadpool_diesel::Runtime;
use deadpool_diesel::sqlite::{Hook, HookError, Manager, Pool};
use crate::database::{BatchExecute, sql_query};
use futures::channel::mpsc::channel;
use futures::future::join_all;
use tokio::sync::mpsc::{Sender, UnboundedSender, unbounded_channel};
use tracing::{error, log::LevelFilter};

use crate::bot::InternalError;

pub use tag_tables::{E621Checksums, TagSnapshot};
pub use tag_model::{PublicRule, TagInput, TagScorer};
pub use moderation::ModerationLabel;
pub use triage::{FeedRow, FoundSet, PreviewFile, TriageRow};
pub use job::{Job, JobKind, Priority, MAX_ATTEMPTS, retry_delay};

use super::DatabaseError;
use super::User;

use diesel::prelude::*;
use diesel::result::Error;
use diesel_migrations::{embed_migrations, EmbeddedMigrations, MigrationHarness};

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("./migrations");

pub type SqlitePool = deadpool_diesel::Pool<deadpool_diesel::Manager<diesel::SqliteConnection>>;

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
    rule: PublicRule,
}

impl Database {
    #[tracing::instrument(name = "Database::new", err(Debug))]
    pub async fn new(path: PathBuf, public_tag_min_votes: i64) -> Result::<Self, InternalError> {
        Self::with_pool_size(path, public_tag_min_votes, 8).await
    }

    #[tracing::instrument(name = "Database::with_pool_size", err(Debug))]
    pub async fn with_pool_size(path: PathBuf, public_tag_min_votes: i64, pool_size: usize) -> Result::<Self, InternalError> {
        let manager = Manager::new(path.to_str().unwrap(), Runtime::Tokio1);
         let pool = Pool::builder(manager)
        .max_size(pool_size)
        .pre_recycle(Hook::async_fn(|obj, metrics| {
            Box::pin(async move {
                if metrics.recycle_count % 1_000 == 0 {
                    let res = obj.interact(|conn| conn.batch_execute("PRAGMA optimize;")).await;
                match res {
                    Ok(_) => Ok(()),
                    // hopeless wrangling with error types here, idk how to get the diesel error
                    // into a HookError
                    Err(_err) => {
                        print!("sqlite error!!!");
                        Err(HookError::message("error configuring database connection"))
                    }
                }
                } else {
                    Ok(())
                }
            })
        })) // TODO: add a hook that calls optimize before the connection is recycled
        .recycle_timeout(Some(Duration::from_hours(1)))
        .post_create(Hook::async_fn(|obj, _| {
            Box::pin(async move {
                let res = obj
                    .interact(|conn| {
                       
            conn.batch_execute("PRAGMA busy_timeout = 60000;").unwrap();
            conn.batch_execute("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA wal_autocheckpoint = 1000; PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
            conn.batch_execute("PRAGMA foreign_keys = ON; PRAGMA temp_store = MEMORY;")
                .unwrap();
            conn.batch_execute("PRAGMA cache_size = -65536; PRAGMA mmap_size = 4294967296;").unwrap();
            conn.batch_execute("PRAGMA optimize=0x10002;").unwrap();
                    })
                    .await;
                match res {
                    Ok(_) => Ok(()),
                    // hopeless wrangling with error types here, idk how to get the diesel error
                    // into a HookError
                    Err(_err) => {
                        print!("sqlite error!!!");
                        Err(HookError::message("error configuring database connection"))
                    }
                }
            })
        }))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("pool to be valid");

        let database = Self { pool, rule: PublicRule::new(public_tag_min_votes) };

        database.health_check().await?;
        database.run_migrations().await?;

        Ok(database)
    }

    async fn exec<F, T, E>(&self, operation: F) -> Result<T, E>
    where
        F: FnOnce(&mut SqliteConnection) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<deadpool::managed::PoolError<deadpool_diesel::Error>> 
            + From<deadpool_diesel::InteractError> 
            + Send + 'static,
    {
        self.pool.get().await?.interact(operation).await?
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn health_check(&self) -> Result<(), DatabaseError> {
        self.exec(|conn| {
                // ensures that the math extensions are activated
                let result = sql_query("SELECT sin(0)").execute(conn)?;
                Ok(())
            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn vacuum(&self) -> Result<(), DatabaseError> {
        self.exec(|conn| {
                let result = sql_query("VACUUM").execute(conn)?;
                Ok(())
            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn run_migrations(&self) -> Result<(), DatabaseError> {
        self.exec(|conn| {
                conn.batch_execute(
                    "CREATE TABLE IF NOT EXISTS __diesel_schema_migrations (version VARCHAR(50) PRIMARY KEY NOT NULL, run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP);
                     UPDATE __diesel_schema_migrations SET version = CASE version
                        WHEN '1' THEN '0001' WHEN '2' THEN '0002' WHEN '3' THEN '0003' WHEN '4' THEN '0004' WHEN '5' THEN '0005'
                        WHEN '6' THEN '0006' WHEN '7' THEN '0007' WHEN '202602061804220000' THEN '0008' WHEN '202602070838160000' THEN '0009'
                        WHEN '8' THEN '0010' WHEN '9' THEN '0011' WHEN '10' THEN '0012' ELSE version END;",
                )?;
                conn.run_pending_migrations(MIGRATIONS)
                    .map_err(|err| anyhow::anyhow!(err.to_string()))?;

                Ok(())
            })
            .await
    }
}
