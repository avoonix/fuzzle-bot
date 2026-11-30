use std::{future::Future, sync::Arc, time::Duration};

use bytes::Bytes;
use chrono::{DateTime, Utc};

pub struct Request {
    pub url: String,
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
    pub fn new(user_agent: &str) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .user_agent(user_agent)
            .timeout(Duration::from_mins(10))
            .build()?;
        Ok(Self {
            transport: Arc::new(ReqwestTransport(client)),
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

pub struct ReqwestTransport(reqwest::Client);

impl Transport for ReqwestTransport {
    async fn send(&self, request: Request) -> Result<Response, TransportError> {
        let map_err = |err: reqwest::Error| {
            if err.is_timeout() {
                TransportError::Timeout
            } else {
                TransportError::Failed(err.to_string())
            }
        };
        let response = self.0.get(request.url).send().await.map_err(map_err)?;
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
}

pub struct OsRng;

impl Rng for OsRng {
    fn next_u64(&self) -> u64 {
        rand::random()
    }
}
