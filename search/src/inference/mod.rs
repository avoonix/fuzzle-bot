use std::{sync::Arc, time::Instant};

use bytes::Bytes;
use env::{Body, Env, Request, Transport, TransportError};
use serde::{Deserialize, Serialize};

use crate::models::EmbeddingModel;

#[derive(Debug, thiserror::Error)]
pub enum InferenceError {
    #[error("inference service not configured")]
    NotConfigured,
    #[error("inference service unreachable: {0}")]
    Unreachable(String),
    #[error("inference request timed out")]
    Timeout,
    #[error("model {0} is not served")]
    ModelMissing(&'static str),
    #[error("inference service rejected the request: {0}")]
    Rejected(String),
    #[error("inference service answered {0}")]
    Status(u16),
    #[error("invalid inference response: {0}")]
    Json(#[from] serde_json::Error),
}

impl InferenceError {
    pub const fn is_waiting(&self) -> bool {
        matches!(self, Self::NotConfigured | Self::Unreachable(_) | Self::ModelMissing(_) | Self::Status(503))
    }
}

#[derive(Clone)]
pub struct Inference<E: Env> {
    env: E,
    url: Option<Arc<str>>,
    trace_headers: fn() -> Vec<(&'static str, String)>,
}

#[derive(Deserialize)]
struct ImageResponse {
    vector: Vec<f32>,
}

#[derive(Serialize)]
struct TextsRequest<'a> {
    texts: &'a [String],
}

#[derive(Deserialize)]
struct TextsResponse {
    vectors: Vec<Vec<f32>>,
}

impl<E: Env> Inference<E> {
    pub fn new(env: E, url: Option<&str>, trace_headers: fn() -> Vec<(&'static str, String)>) -> Self {
        Self {
            env,
            url: url.map(|url| url.trim_end_matches('/').into()),
            trace_headers,
        }
    }

    pub const fn is_configured(&self) -> bool {
        self.url.is_some()
    }

    #[tracing::instrument(skip(self, image), fields(model = model.id), err(Debug))]
    pub async fn image(&self, model: &EmbeddingModel, image: Bytes) -> Result<Vec<f32>, InferenceError> {
        let body = Body {
            content_type: "application/octet-stream".to_owned(),
            bytes: image,
        };
        let response: ImageResponse = self.post(model, "image", body).await?;
        Ok(response.vector)
    }

    #[tracing::instrument(skip(self), fields(model = model.id), err(Debug))]
    pub async fn texts(&self, model: &EmbeddingModel, texts: &[String]) -> Result<Vec<Vec<f32>>, InferenceError> {
        let body = Body::json(serde_json::to_vec(&TextsRequest { texts })?.into());
        let response: TextsResponse = self.post(model, "texts", body).await?;
        Ok(response.vectors)
    }

    pub async fn text(&self, model: &EmbeddingModel, text: String) -> Result<Vec<f32>, InferenceError> {
        self.texts(model, &[text])
            .await?
            .pop()
            .ok_or(InferenceError::Status(200))
    }

    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        model: &EmbeddingModel,
        kind: &'static str,
        body: Body,
    ) -> Result<T, InferenceError> {
        let url = self.url.as_ref().ok_or(InferenceError::NotConfigured)?;
        let request = Request {
            headers: (self.trace_headers)(),
            body: Some(body),
            ..Request::get(format!("{url}/models/{}/{kind}", model.id))
        };
        let labels = [("model", model.id), ("kind", kind)];
        let start = Instant::now();
        let result = self.env.transport().send(request).await;
        metrics::histogram!("fuzzle_inference_duration_seconds", &labels).record(start.elapsed().as_secs_f64());
        let result = match result {
            Err(TransportError::Timeout) => Err(InferenceError::Timeout),
            Err(TransportError::Failed(e)) => Err(InferenceError::Unreachable(e)),
            Ok(response) => match response.status {
                200 => serde_json::from_slice(&response.body).map_err(InferenceError::from),
                404 => Err(InferenceError::ModelMissing(model.id)),
                400 => Err(InferenceError::Rejected(String::from_utf8_lossy(&response.body).into_owned())),
                status => Err(InferenceError::Status(status)),
            },
        };
        if result.is_err() {
            metrics::counter!("fuzzle_inference_errors_total", &labels).increment(1);
        }
        result
    }
}
