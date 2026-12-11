use std::{sync::Arc, time::Instant};

use bytes::Bytes;
use env::{Body, Env, Request, Transport, TransportError};
use serde::{Deserialize, Serialize};

use image::{DynamicImage, RgbImage, RgbaImage, imageops::FilterType};

use crate::models::EmbeddingModel;

pub fn pixels(model: &EmbeddingModel, file: &[u8]) -> Result<Vec<u8>, image::ImageError> {
    let image = image::load_from_memory(file)?;
    let image = if image.color().has_alpha() {
        DynamicImage::ImageRgb8(on_background(&image.to_rgba8()))
    } else {
        image
    };
    Ok(image
        .resize_exact(model.image_size, model.image_size, FilterType::Triangle)
        .to_rgb8()
        .into_raw())
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn on_background(rgba: &RgbaImage) -> RgbImage {
    let luminance = |p: &image::Rgba<u8>| {
        0.114f32.mul_add(f32::from(p[2]), 0.587f32.mul_add(f32::from(p[1]), 0.299 * f32::from(p[0]))) / 255.0
    };
    let visible: Vec<_> = rgba.pixels().filter(|p| p[3] >= 128).collect();
    let bright = visible.iter().filter(|p| luminance(p) >= 0.9).count();
    // white content (text, logos) would vanish on white
    let background = if !visible.is_empty() && bright * 10 >= visible.len() * 9 {
        128.0
    } else {
        255.0
    };
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y);
        let alpha = f32::from(p[3]) / 255.0;
        image::Rgb(std::array::from_fn(|c| f32::from(p[c]).mul_add(alpha, background * (1.0 - alpha)).round() as u8))
    })
}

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
    pub fn new(env: E, url: Option<&str>) -> Self {
        Self {
            env,
            url: url.map(|url| url.trim_end_matches('/').into()),
        }
    }

    pub const fn is_configured(&self) -> bool {
        self.url.is_some()
    }

    #[tracing::instrument(skip(self, pixels), fields(model = model.id), err(Debug))]
    pub async fn image(&self, model: &EmbeddingModel, pixels: Bytes) -> Result<Vec<f32>, InferenceError> {
        let body = Body {
            content_type: "application/octet-stream".to_owned(),
            bytes: pixels,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn corner_on_background(colour: [u8; 4]) -> [u8; 3] {
        let image = RgbaImage::from_fn(64, 64, |x, y| {
            image::Rgba(if (10..50).contains(&x) && y >= 40 {
                colour
            } else {
                [0; 4]
            })
        });
        on_background(&image).get_pixel(0, 0).0
    }

    #[test]
    fn white_content_goes_on_grey() {
        assert_eq!(corner_on_background([255, 255, 255, 255]), [128; 3]);
    }

    #[test]
    fn other_content_goes_on_white() {
        for colour in [[0, 0, 0, 255], [230, 120, 30, 255], [250, 250, 250, 100], [0; 4]] {
            assert_eq!(corner_on_background(colour), [255; 3], "{colour:?}");
        }
    }
}
