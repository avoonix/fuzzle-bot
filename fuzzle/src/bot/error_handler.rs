use std::future::Future;

use tracing::{Instrument, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;

use super::{BotError, InternalError};

pub fn report_periodic_task_error<T>(result: Result<T, InternalError>) {
    // errors are usually collected in jaeger
    match result {
        Ok(_) => {}
        Err(err) => tracing::error!("periodic task error: {err:?}"),
    }
}

pub fn report_bot_error(result: &BotError) {
    match result {
        BotError::InternalError(error) => {
            tracing::error!("handlererror: {error:?}");
            tracing::Span::current().set_status(opentelemetry::trace::Status::Error {
                description: format!("bot error {error:?}").into(),
            });
        }
        BotError::UserError(_) => {}
    }
}

pub fn report_internal_error_result<T>(result: Result<T, BotError>) {
    match result {
        Ok(_) => {}
        Err(BotError::InternalError(error)) => tracing::error!("handler error: {error:?}"),
        Err(BotError::UserError(_)) => {}
    }
}

pub async fn run_handler<F: Future<Output = Result<(), BotError>>>(
    span: Span,
    handler: impl Future<Output = Result<(), BotError>>,
    show_error: impl FnOnce(BotError) -> F,
) {
    async move {
        if let Err(error) = handler.await {
            report_bot_error(&error);
            report_internal_error_result(show_error(error).await);
        }
    }
    .instrument(span)
    .await;
}
