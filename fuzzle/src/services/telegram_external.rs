use std::sync::Arc;

use env::{Body, Env, Request, Transport};
use serde::{Deserialize, de::DeserializeOwned};

use crate::{fmetrics::trace_headers, util::StickerSetId};

#[derive(Clone)]
pub struct ExternalTelegramService<E: Env> {
    env: E,
    base_url: Option<Arc<str>>,
}

/// Telegram features handled by an external service
impl<E: Env> ExternalTelegramService<E> {
    pub fn new(env: E, base_url: Option<&str>) -> Self {
        Self {
            env,
            base_url: base_url.map(|url| url.trim_end_matches('/').into()),
        }
    }

    pub const fn is_configured(&self) -> bool {
        self.base_url.is_some()
    }

    #[tracing::instrument(skip(self))]
    pub async fn get_sticker_pack_id(&self, name: String) -> Option<StickerPackResponse> {
        let body = serde_json::to_vec(&serde_json::json!({ "short_name": name })).ok()?;
        self.call("/stickers/resolve", Some(Body::json(body.into()))).await
    }

    #[tracing::instrument(skip(self))]
    pub async fn list_discovered_sticker_packs(&self, offset: usize, limit: usize) -> Option<StickerPacksResponse> {
        self.call(&format!("/stickers/packs?offset={offset}&limit={limit}"), None)
            .await
    }

    async fn call<T: DeserializeOwned>(&self, path: &str, body: Option<Body>) -> Option<T> {
        let base_url = self.base_url.as_ref()?;
        let request = Request {
            headers: trace_headers(),
            body,
            ..Request::get(format!("{base_url}{path}"))
        };
        match self.env.transport().send(request).await {
            Ok(response) if response.status == 200 => match serde_json::from_slice(&response.body) {
                Ok(response) => Some(response),
                Err(e) => {
                    tracing::warn!(error = %e, "Invalid external telegram service response");
                    None
                }
            },
            Ok(response) => {
                tracing::warn!(status = response.status, "External telegram service returned error status");
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to call External telegram service");
                None
            }
        }
    }
}

#[derive(Deserialize, Debug)]
pub struct StickerPackResponse {
    pub short_name: String,
    pub title: String,
    pub telegram_pack_id: i64,
}

#[derive(Deserialize, Debug)]
pub struct StickerPacksResponse {
    pub packs: Vec<StickerPackResponseEntry>,
}

#[derive(Deserialize, Debug)]
pub struct StickerPackResponseEntry {
    pub short_name: StickerSetId,
    pub title: String,
    pub telegram_pack_id: Option<i64>,
}
