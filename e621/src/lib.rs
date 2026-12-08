mod filter;

use bytes::Bytes;
use env::{Env, Request, Transport, TransportError};
use flate2::read::GzDecoder;
use serde::{Deserialize, de::DeserializeOwned};

pub use filter::*;

pub const EXPORTS_URL: &str = "https://e621.net/db_exports.json";
const USER_AGENT: &str = concat!("fuzzle-bot/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, thiserror::Error)]
pub enum E621Error {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("{url} answered with status {status}")]
    Status { url: String, status: u16 },
    #[error("invalid db_exports.json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid csv: {0}")]
    Csv(#[from] csv::Error),
    #[error("{0} missing in db_exports.json")]
    MissingExport(&'static str),
}

#[derive(Debug, Clone, Deserialize)]
pub struct DbExport {
    pub name: String,
    pub checksum: String,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TagRow {
    pub name: String,
    pub category: i8,
    pub post_count: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AliasRow {
    pub antecedent_name: String,
    pub consequent_name: String,
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImplicationRow {
    pub antecedent_name: String,
    pub consequent_name: String,
    pub status: String,
    #[serde(default)]
    pub descendant_names: String,
}

pub const TAGS: &str = "tags";
pub const ALIASES: &str = "tag_aliases";
pub const IMPLICATIONS: &str = "tag_implications";

pub fn find_export(exports: &[DbExport], name: &'static str) -> Result<DbExport, E621Error> {
    exports
        .iter()
        .find(|e| e.name == name)
        .cloned()
        .ok_or(E621Error::MissingExport(name))
}

pub fn parse_csv_gz<T: DeserializeOwned>(gz: &[u8]) -> Result<Vec<T>, E621Error> {
    let mut reader = csv::Reader::from_reader(GzDecoder::new(gz));
    reader.headers()?;
    Ok(reader.into_deserialize().collect::<Result<_, _>>()?)
}

pub struct E621Client<E: Env> {
    env: E,
}

impl<E: Env> E621Client<E> {
    pub const fn new(env: E) -> Self {
        Self { env }
    }

    pub async fn exports(&self) -> Result<Vec<DbExport>, E621Error> {
        Ok(serde_json::from_slice(&self.get(EXPORTS_URL).await?)?)
    }

    pub async fn download(&self, export: &DbExport) -> Result<Bytes, E621Error> {
        self.get(&export.url).await
    }

    async fn get(&self, url: &str) -> Result<Bytes, E621Error> {
        let response = self
            .env
            .transport()
            .send(Request {
                headers: vec![("user-agent", USER_AGENT.to_owned())],
                ..Request::get(url)
            })
            .await?;
        if !(200..300).contains(&response.status) {
            return Err(E621Error::Status {
                url: url.to_owned(),
                status: response.status,
            });
        }
        Ok(response.body)
    }
}

#[cfg(test)]
mod tests;
