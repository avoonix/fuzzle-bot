use anyhow::Result;
use flate2::read::GzDecoder;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};

#[derive(serde::Deserialize)]
struct DbExport {
    name: String,
    checksum: String,
    url: String,
}

pub async fn sync_e621_exports(dir: &Path, kinds: &[&str]) -> Result<()> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("fuzzle-bot/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let exports: Vec<DbExport> = client
        .get("https://e621.net/db_exports.json")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    tokio::fs::create_dir_all(dir).await?;
    for kind in kinds {
        let export = exports
            .iter()
            .find(|e| e.name == *kind)
            .ok_or_else(|| anyhow::anyhow!("{kind} missing in db_exports.json"))?;
        if !export.checksum.chars().all(|c| c.is_ascii_alphanumeric()) {
            anyhow::bail!("unexpected checksum for {kind}: {}", export.checksum);
        }
        let path = dir.join(format!("{kind}-{}.csv.gz", export.checksum));
        if path.exists() {
            continue;
        }
        let bytes = client
            .get(&export.url)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        let partial = path.with_extension("part");
        tokio::fs::write(&partial, &bytes).await?;
        tokio::fs::rename(&partial, &path).await?;
        for old in cached_exports(dir, kind)? {
            if old != path {
                tokio::fs::remove_file(old).await?;
            }
        }
    }
    Ok(())
}

pub fn read_cached_e621_export<T: DeserializeOwned>(dir: &Path, kind: &str) -> Result<Vec<T>> {
    let newest = cached_exports(dir, kind)?
        .into_iter()
        .max_by_key(|path| path.metadata().and_then(|m| m.modified()).ok());
    let Some(path) = newest else {
        tracing::warn!("no cached e621 {kind} export");
        return Ok(vec![]);
    };
    let reader = csv::Reader::from_reader(GzDecoder::new(std::fs::File::open(path)?));
    Ok(reader.into_deserialize().collect::<Result<Vec<T>, csv::Error>>()?)
}

fn cached_exports(dir: &Path, kind: &str) -> Result<Vec<PathBuf>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(vec![]);
    };
    let prefix = format!("{kind}-");
    let mut paths = vec![];
    for entry in entries {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.starts_with(&prefix) && name.ends_with(".csv.gz") {
            paths.push(path);
        }
    }
    Ok(paths)
}
