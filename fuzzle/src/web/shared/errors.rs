use actix_web::{HttpResponse, ResponseError, body::BoxBody};

use crate::bot::{BotError, InternalError};

impl ResponseError for BotError {
    fn error_response(&self) -> HttpResponse<BoxBody> {
        HttpResponse::InternalServerError().finish() // TODO: better error for common user-facing errors
    }
}
impl ResponseError for InternalError {
    fn error_response(&self) -> HttpResponse<BoxBody> {
        HttpResponse::InternalServerError().finish() // TODO: better error for common user-facing errors
    }
}
