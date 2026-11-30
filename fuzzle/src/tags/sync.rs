use std::path::PathBuf;

use chrono::TimeDelta;
use e621::{Cutoff, DbExport, E621Client};
use env::{Clock, Env};

use crate::{
    background_tasks::TagManagerService,
    database::{Database, DatabaseError, E621Checksums},
};

const SYNC_INTERVAL: TimeDelta = TimeDelta::days(1);

#[derive(Debug, thiserror::Error)]
pub enum TagSyncError {
    #[error(transparent)]
    E621(#[from] e621::Error),
    #[error(transparent)]
    Database(#[from] DatabaseError),
    #[error("tag cache: {0}")]
    Io(#[from] std::io::Error),
    #[error("parsing task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("unexpected checksum {0:?} in db_exports.json")]
    Checksum(String),
}

pub struct TagSync<E: Env> {
    env: E,
    client: E621Client<E>,
    database: Database,
    tag_manager: TagManagerService,
    cutoff: Cutoff,
    cache_dir: PathBuf,
}

impl<E: Env> TagSync<E> {
    pub fn new(
        env: E,
        database: Database,
        tag_manager: TagManagerService,
        cutoff: Cutoff,
        cache_dir: PathBuf,
    ) -> Self {
        Self {
            client: E621Client::new(env.clone()),
            env,
            database,
            tag_manager,
            cutoff,
            cache_dir,
        }
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn step(&self) -> Result<(), TagSyncError> {
        let built = self.database.build_tag_tables_if_missing().await?;
        if self.sync_if_due().await? || built {
            self.tag_manager.reload().await?;
        }
        self.database.add_missing_implied_tags().await?;
        Ok(())
    }

    async fn sync_if_due(&self) -> Result<bool, TagSyncError> {
        let now = self.env.clock().now().naive_utc();
        let last = self.database.get_e621_sync().await?;
        if last
            .as_ref()
            .is_some_and(|(checked_at, _)| now - *checked_at < SYNC_INTERVAL)
        {
            return Ok(false);
        }
        let exports = self.client.exports().await?;
        let tags = e621::find_export(&exports, e621::TAGS)?;
        let aliases = e621::find_export(&exports, e621::ALIASES)?;
        let implications = e621::find_export(&exports, e621::IMPLICATIONS)?;
        let checksums = E621Checksums {
            tags: Some(tags.checksum.clone()),
            aliases: Some(aliases.checksum.clone()),
            implications: Some(implications.checksum.clone()),
        };
        if last.is_some_and(|(_, stored)| stored == checksums) {
            self.database.set_e621_checked(now).await?;
            return Ok(false);
        }

        let files = [
            self.fetch(&tags).await?,
            self.fetch(&aliases).await?,
            self.fetch(&implications).await?,
        ];
        let cutoff = self.cutoff;
        let parsed = tokio::task::spawn_blocking(move || {
            let [tags, aliases, implications] = &files;
            Ok::<_, e621::Error>(e621::filter(
                e621::parse_csv_gz(tags)?,
                e621::parse_csv_gz(aliases)?,
                e621::parse_csv_gz(implications)?,
                &cutoff,
            ))
        })
        .await?;
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(err) => {
                for export in [&tags, &aliases, &implications] {
                    tokio::fs::remove_file(self.cache_path(export)).await?;
                }
                return Err(err.into());
            }
        };
        self.database
            .replace_e621_tags(parsed, checksums, now)
            .await?;
        Ok(true)
    }

    async fn fetch(&self, export: &DbExport) -> Result<Vec<u8>, TagSyncError> {
        if !export.checksum.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(TagSyncError::Checksum(export.checksum.clone()));
        }
        let path = self.cache_path(export);
        if let Ok(bytes) = tokio::fs::read(&path).await {
            return Ok(bytes);
        }
        let bytes = self.client.download(export).await?;
        tokio::fs::create_dir_all(&self.cache_dir).await?;
        let partial = path.with_extension("part");
        tokio::fs::write(&partial, &bytes).await?;
        tokio::fs::rename(&partial, &path).await?;
        let prefix = format!("{}-", export.name);
        let mut entries = tokio::fs::read_dir(&self.cache_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(&prefix) && entry.path() != path {
                tokio::fs::remove_file(entry.path()).await?;
            }
        }
        Ok(bytes.to_vec())
    }

    fn cache_path(&self, export: &DbExport) -> PathBuf {
        self.cache_dir
            .join(format!("{}-{}.csv.gz", export.name, export.checksum))
    }
}
