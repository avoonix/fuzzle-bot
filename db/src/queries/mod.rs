mod edge;
mod export;
mod incoming;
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

use std::sync::PoisonError;
use std::{path::PathBuf, time::Duration};

use crate::{BatchExecute, sql_query};
use deadpool::managed::{Metrics, Pool, PoolError, RecycleError, RecycleResult};
use diesel::ConnectionError;
use diesel::connection::{AnsiTransactionManager, TransactionManager as _};
use std::sync::Arc;
use tracing::Instrument as _;

pub use edge::EdgePayload;
pub use incoming::{NewUpdate, StoredUpdate};
pub use job::{Job, JobKind, MAX_ATTEMPTS, Priority, retry_delay};
pub use tag_model::{HumanVote, PublicRule, TagInput};
pub use tag_tables::{E621Checksums, TagSnapshot};
pub use triage::{FeedRow, PreviewFile};

use super::DatabaseError;

use diesel::prelude::*;
use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("./migrations");

pub type SqlitePool = Pool<SqliteManager>;

pub struct SqliteManager {
    url: String,
    random: Option<Random>,
}

pub type Random = Arc<dyn Fn() -> u64 + Send + Sync>;

diesel::define_sql_function! {
    #[sql_name = "random"]
    fn env_random() -> diesel::sql_types::BigInt;
}

impl deadpool::managed::Manager for SqliteManager {
    type Type = Arc<std::sync::Mutex<SqliteConnection>>;
    type Error = ConnectionError;

    async fn create(&self) -> Result<Self::Type, ConnectionError> {
        let (url, random) = (self.url.clone(), self.random.clone());
        let conn = env::blocking(move || {
            let mut conn = SqliteConnection::establish(&url)?;
            if let Some(random) = random {
                let random = std::panic::AssertUnwindSafe(random);
                env_random_utils::register_nondeterministic_impl(&mut conn, move || random().cast_signed()).map_err(ConnectionError::CouldntSetupConfiguration)?;
            }
            conn.batch_execute(
                "PRAGMA busy_timeout = 60000;
                 PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA wal_autocheckpoint = 1000; PRAGMA wal_checkpoint(TRUNCATE);
                 PRAGMA foreign_keys = ON; PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -65536; PRAGMA mmap_size = 4294967296;
                 PRAGMA optimize=0x10002;",
            )
            .map_err(ConnectionError::CouldntSetupConfiguration)?;
            Ok::<_, ConnectionError>(conn)
        })
        .await
        .map_err(|e| ConnectionError::BadConnection(e.to_string()))??;
        Ok(Arc::new(std::sync::Mutex::new(conn)))
    }

    #[expect(clippy::significant_drop_tightening)]
    async fn recycle(&self, conn: &mut Self::Type, metrics: &Metrics) -> RecycleResult<ConnectionError> {
        let (conn, optimize) = (Arc::clone(conn), metrics.recycle_count % 1_000 == 0);
        env::blocking(move || {
            let mut conn = conn
                .lock()
                .ok()
                .ok_or_else(|| RecycleError::message("a panic poisoned the connection"))?;
            if AnsiTransactionManager::is_broken_transaction_manager(&mut *conn) {
                return Err(RecycleError::message("the connection has a broken transaction"));
            }
            if optimize {
                conn.batch_execute("PRAGMA optimize;")
                    .map_err(|e| RecycleError::Backend(ConnectionError::CouldntSetupConfiguration(e)))?;
            }
            Ok(())
        })
        .await
        .map_err(|e| RecycleError::message(e.to_string()))?
    }
}

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
    write: Arc<tokio::sync::Mutex<()>>,
    rule: PublicRule,
    current_models: Arc<[&'static str]>,
}

impl Database {
    #[tracing::instrument(name = "Database::new", err(Debug))]
    pub async fn new(path: PathBuf, public_tag_min_votes: i64) -> Result<Self, DatabaseError> {
        Self::with_pool_size(path, public_tag_min_votes, 8, None, &[]).await
    }

    #[tracing::instrument(name = "Database::with_pool_size", skip(random), err(Debug))]
    pub async fn with_pool_size(
        path: PathBuf,
        public_tag_min_votes: i64,
        pool_size: usize,
        random: Option<Random>,
        current_models: &[&'static str],
    ) -> Result<Self, DatabaseError> {
        let pool = Pool::builder(SqliteManager {
            url: path.to_str().expect("database path to be UTF-8").to_owned(),
            random,
        })
        .max_size(pool_size)
        .recycle_timeout(Some(Duration::from_hours(1)))
        .runtime(deadpool::Runtime::Tokio1)
        .build()
        .expect("pool to be valid");

        let database = Self {
            pool,
            write: Arc::default(),
            rule: PublicRule::new(public_tag_min_votes),
            current_models: current_models.into(),
        };

        database.run_migrations().await?;

        Ok(database)
    }

    pub fn pool_status(&self) -> (usize, usize, usize, usize) {
        let status = self.pool.status();
        (status.max_size, status.size, status.available, status.waiting)
    }

    async fn exec<F, T, E>(&self, operation: F) -> Result<T, E>
    where
        F: FnOnce(&mut SqliteConnection) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<PoolError<ConnectionError>> + From<tokio::task::JoinError> + Send + 'static,
    {
        self.run(operation, None).await
    }

    async fn exec_write<F, T, E>(&self, operation: F) -> Result<T, E>
    where
        F: FnOnce(&mut SqliteConnection) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<PoolError<ConnectionError>> + From<tokio::task::JoinError> + Send + 'static,
    {
        let turn = Arc::clone(&self.write)
            .lock_owned()
            .instrument(tracing::info_span!("write_wait"))
            .await;
        self.run(operation, Some(turn)).await
    }

    async fn run<F, T, E>(&self, operation: F, turn: Option<tokio::sync::OwnedMutexGuard<()>>) -> Result<T, E>
    where
        F: FnOnce(&mut SqliteConnection) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<PoolError<ConnectionError>> + From<tokio::task::JoinError> + Send + 'static,
    {
        let conn = self.pool.get().instrument(tracing::info_span!("pool_get")).await?;
        let span = tracing::Span::current();
        env::blocking(move || {
            let _span = span.enter();
            let conn = &mut *conn.lock().unwrap_or_else(PoisonError::into_inner);
            let read_only = cfg!(feature = "checks") && turn.is_none();
            if read_only {
                conn.batch_execute("PRAGMA query_only = ON")
                    .expect("query_only to be set");
            }
            let result = operation(conn);
            if read_only {
                conn.batch_execute("PRAGMA query_only = OFF")
                    .expect("query_only to be cleared");
            }
            drop(turn);
            result
        })
        .await?
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn vacuum(&self) -> Result<(), DatabaseError> {
        self.exec_write(|conn| {
            sql_query("VACUUM").execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn run_migrations(&self) -> Result<(), DatabaseError> {
        self.exec_write(|conn| {
                conn.batch_execute(
                    "CREATE TABLE IF NOT EXISTS __diesel_schema_migrations (version VARCHAR(50) PRIMARY KEY NOT NULL, run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP);
                     UPDATE __diesel_schema_migrations SET version = CASE version
                        WHEN '1' THEN '0001' WHEN '2' THEN '0002' WHEN '3' THEN '0003' WHEN '4' THEN '0004' WHEN '5' THEN '0005'
                        WHEN '6' THEN '0006' WHEN '7' THEN '0007' WHEN '202602061804220000' THEN '0008' WHEN '202602070838160000' THEN '0009'
                        WHEN '8' THEN '0010' WHEN '9' THEN '0011' WHEN '10' THEN '0012' ELSE version END;",
                )?;
                conn.run_pending_migrations(MIGRATIONS)
                    .map_err(DatabaseError::Migration)?;

                Ok(())
            })
            .await
    }
}
