#[cfg(feature = "testing")]
pub mod testing;

use std::{future::Future, sync::Arc, time::Duration};

use bytes::Bytes;
use chrono::{DateTime, Utc};
use tracing::Instrument as _;

pub struct Request {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Body>,
    pub timeout: Option<Duration>,
}

#[derive(Clone)]
pub struct Body {
    pub content_type: String,
    pub bytes: Bytes,
}

impl Body {
    pub fn json(bytes: Bytes) -> Self {
        Self {
            content_type: "application/json".to_owned(),
            bytes,
        }
    }
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: vec![],
            body: None,
            timeout: None,
        }
    }
}

pub struct Response {
    pub status: u16,
    pub body: Bytes,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("request timed out")]
    Timeout,
    #[error("request failed: {0}")]
    Failed(String),
}

pub trait Transport: Send + Sync + 'static {
    fn send(&self, request: Request) -> impl Future<Output = Result<Response, TransportError>> + Send;
}

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> DateTime<Utc>;
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
    fn sleep_until(&self, at: DateTime<Utc>) -> impl Future<Output = ()> + Send;
}

pub trait Rng: Send + Sync + 'static {
    fn next_u64(&self) -> u64;
}

pub trait Env: Clone + Send + Sync + 'static {
    type Transport: Transport;
    type Clock: Clock;
    type Rng: Rng;

    fn transport(&self) -> &Self::Transport;
    fn clock(&self) -> &Self::Clock;
    fn rng(&self) -> &Self::Rng;
}

#[derive(Clone)]
pub struct RealEnv {
    transport: Arc<ReqwestTransport>,
}

impl RealEnv {
    pub fn new(trace_headers: fn() -> Vec<(&'static str, String)>) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_mins(10))
            .build()?;
        Ok(Self {
            transport: Arc::new(ReqwestTransport { client, trace_headers }),
        })
    }
}

impl Env for RealEnv {
    type Transport = ReqwestTransport;
    type Clock = SystemClock;
    type Rng = OsRng;

    fn transport(&self) -> &ReqwestTransport {
        &self.transport
    }
    fn clock(&self) -> &SystemClock {
        &SystemClock
    }
    fn rng(&self) -> &OsRng {
        &OsRng
    }
}

pub struct ReqwestTransport {
    client: reqwest::Client,
    trace_headers: fn() -> Vec<(&'static str, String)>,
}

fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

impl Transport for ReqwestTransport {
    async fn send(&self, request: Request) -> Result<Response, TransportError> {
        let span = tracing::info_span!("http request", otel.kind = "client", peer.service = host(&request.url));
        self.send_traced(request).instrument(span).await
    }
}

impl ReqwestTransport {
    async fn send_traced(&self, request: Request) -> Result<Response, TransportError> {
        let map_err = |err: reqwest::Error| {
            if err.is_timeout() {
                TransportError::Timeout
            } else {
                TransportError::Failed(err.without_url().to_string())
            }
        };
        let mut builder = match request.body {
            Some(body) => self
                .client
                .post(request.url)
                .header("content-type", body.content_type)
                .body(body.bytes),
            None => self.client.get(request.url),
        };
        for (name, value) in request.headers.into_iter().chain((self.trace_headers)()) {
            builder = builder.header(name, value);
        }
        if let Some(timeout) = request.timeout {
            builder = builder.timeout(timeout);
        }
        let response = builder.send().await.map_err(map_err)?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(map_err)?;
        Ok(Response { status, body })
    }
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
    async fn sleep_until(&self, at: DateTime<Utc>) {
        tokio::time::sleep((at - Utc::now()).to_std().unwrap_or_default()).await;
    }
}

pub struct OsRng;

impl Rng for OsRng {
    fn next_u64(&self) -> u64 {
        rand::random()
    }
}

pub fn single_threaded() -> bool {
    tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread)
}

pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, tokio::task::JoinError> {
    if single_threaded() {
        return Ok(f());
    }
    tokio::task::spawn_blocking(f).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn errors_leave_out_the_url_with_the_bot_token() {
        let transport = &RealEnv::new(Vec::new).expect("real env").transport;
        let error = transport
            .send(Request::get("http://127.0.0.1:1/bot123:SECRET/sendMessage"))
            .await
            .err()
            .expect("port 1 answered");
        assert!(matches!(error, TransportError::Failed(_)));
        assert!(!error.to_string().contains("SECRET"), "{error}");
    }

    #[test]
    fn spans_name_only_the_host() {
        assert_eq!(host("https://api.telegram.org/bot123:SECRET/sendMessage"), "api.telegram.org");
        assert_eq!(host("http://onnx-inference:8000/models/m/texts"), "onnx-inference");
    }
}
