use std::sync::PoisonError;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};

use crate::{Clock, Env, Request, Response, Rng, Transport, TransportError};

#[derive(Clone, Default)]
pub struct TestEnv(Arc<Inner>);

#[derive(Default)]
struct Inner {
    clock: TestClock,
    transport: TestTransport,
}

#[derive(Default)]
pub struct TestClock(Mutex<DateTime<Utc>>);

#[derive(Default)]
pub struct TestTransport {
    responses: Mutex<VecDeque<Result<Response, TransportError>>>,
    requests: Mutex<Vec<Request>>,
}

pub struct NoRng;

impl TestEnv {
    pub fn respond(&self, status: u16, body: impl Into<bytes::Bytes>) {
        self.0
            .transport
            .responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Ok(Response { status, body: body.into() }));
    }

    pub fn fail(&self, error: TransportError) {
        self.0
            .transport
            .responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Err(error));
    }

    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.0.transport.requests.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    async fn sleep(&self, duration: Duration) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) += duration;
    }
    async fn sleep_until(&self, at: DateTime<Utc>) {
        if self.now() < at {
            std::future::pending::<()>().await;
        }
    }
}

impl Rng for NoRng {
    fn next_u64(&self) -> u64 {
        0
    }
}

impl Transport for TestTransport {
    async fn send(&self, request: Request) -> Result<Response, TransportError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        self.responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .expect("no response left")
    }
}

impl Env for TestEnv {
    type Transport = TestTransport;
    type Clock = TestClock;
    type Rng = NoRng;

    fn transport(&self) -> &TestTransport {
        &self.0.transport
    }
    fn clock(&self) -> &TestClock {
        &self.0.clock
    }
    fn rng(&self) -> &NoRng {
        &NoRng
    }
}
