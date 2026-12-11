#![expect(clippy::same_name_method)]
use crate::bot::BotError;
use crate::bot::not_found;
use std::collections::HashSet;

use actix_web::{
    HttpResponse, Responder,
    cookie::{Cookie, SameSite, time::Duration},
    error::ErrorUnauthorized,
    get,
    http::header::{self, CacheControl, CacheDirective},
    web::{self, Path, Query},
};
use itertools::Itertools;

use crate::{
    sticker::{create_sticker_thumbnail, fetch_sticker_file},
    web::{
        server::WebAppInitData,
        shared::{AppState, HOUR, thumbnail_cache_control_header},
    },
};

use crate::web::server::auth::AUTH_COOKIE_NAME;
use crate::web::server::{AuthData, AuthenticatedUser};
use db::{StickerId, StickerSetId};
use web::Data;

// TODO: serve static files like robots.txt and favicon.ico

#[actix_web::get("/files/stickers/{sticker_id}/thumbnail.png")]
async fn sticker_files(sticker_id: Path<StickerId>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let sticker_id = sticker_id.into_inner();
    let file = data
        .database
        .get_sticker_file_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("file of sticker {sticker_id}")))?;
    let file_id = file
        .thumbnail_file_id
        .ok_or_else(|| not_found(format!("thumbnail of sticker {sticker_id}")))?;
    let (buf, _) = fetch_sticker_file(file_id, &data.services.bot_api).await?;
    Ok(HttpResponse::Ok()
        .insert_header(thumbnail_cache_control_header())
        .insert_header(header::ContentType::png())
        .body(buf))
}

#[actix_web::get("/thumbnails/sticker-set/{setId}/image.png")]
#[tracing::instrument(skip(data))]
async fn sticker_set_thumbnail(set_id: Path<StickerSetId>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let set_id = set_id.into_inner();
    let set = data
        .database
        .get_sticker_set_by_id(&set_id)
        .await?
        .ok_or_else(|| not_found(format!("sticker set {set_id}")))?;
    if set.last_fetched.is_none() {
        return Ok(HttpResponse::InternalServerError().finish());
    }
    let stickers = data.database.get_all_stickers_in_set(&set_id).await?;
    let files = data
        .database
        .get_sticker_files_by_ids(stickers.into_iter().map(|s| s.sticker_file_id).collect_vec().as_ref())
        .await?;
    let buf = create_sticker_thumbnail(files, 400, &data.services.bot_api).await?;
    Ok(HttpResponse::Ok()
        .insert_header(thumbnail_cache_control_header())
        .insert_header(header::ContentType::png())
        .body(buf))
}

#[actix_web::get("/thumbnails/compare-sticker-sets/{setId1}/{setId2}/image.png")]
#[tracing::instrument(skip(data))]
async fn sticker_comparison_thumbnail(
    path: Path<(StickerSetId, StickerSetId)>,
    data: Data<AppState>,
) -> Result<impl Responder, BotError> {
    let (set_id_a, set_id_b) = path.into_inner();
    let stickers_a = data.database.get_all_stickers_in_set(&set_id_a).await?;
    let stickers_b = data.database.get_all_stickers_in_set(&set_id_b).await?;
    let file_hashes: HashSet<_> = stickers_a.into_iter().map(|s| s.sticker_file_id).collect();
    let common = stickers_b
        .into_iter()
        .map(|s| s.sticker_file_id)
        .filter(|s| file_hashes.contains(s))
        .collect_vec();
    let files = data.database.get_sticker_files_by_ids(&common).await?;
    let buf = create_sticker_thumbnail(files, 400, &data.services.bot_api).await?;
    Ok(HttpResponse::Ok()
        .insert_header(thumbnail_cache_control_header())
        .insert_header(header::ContentType::png())
        .body(buf))
}

fn assets_cache_control_header() -> CacheControl {
    CacheControl(if cfg!(debug_assertions) {
        vec![CacheDirective::NoStore]
    } else {
        vec![
            CacheDirective::Public,
            CacheDirective::Extension("stale-while-revalidate".into(), None),
            CacheDirective::Extension("stale-if-error".into(), None),
            CacheDirective::MaxAge(1 * HOUR),
        ]
    })
}

#[get("logout")]
#[tracing::instrument]
async fn logout(user: AuthenticatedUser) -> impl Responder {
    let mut cookie = Cookie::new(AUTH_COOKIE_NAME, "");
    cookie.make_removal();

    HttpResponse::Ok().cookie(cookie).body("logged out")
}

#[get("login")]
#[tracing::instrument(skip(data))]
async fn login(Query(info): Query<AuthData>, data: Data<AppState>) -> actix_web::Result<impl Responder> {
    if !info.check(data.config.telegram_bot_token.clone()) {
        return Err(ErrorUnauthorized("invalid auth data"));
    }
    let cookie = Cookie::build(AUTH_COOKIE_NAME, serde_json::to_string(&info)?)
        .max_age(Duration::DAY * 30)
        .same_site(SameSite::Lax)
        .secure(true)
        .http_only(true)
        .finish();
    Ok(HttpResponse::Ok()
        .cookie(cookie)
        .insert_header((header::LOCATION, "/"))
        .status(actix_web::http::StatusCode::TEMPORARY_REDIRECT)
        .finish())
}

#[get("login-webapp")]
#[tracing::instrument(skip(data))]
async fn login_webapp(
    init_data: web::Query<WebAppInitData>,
    data: web::Data<AppState>,
) -> actix_web::Result<impl Responder> {
    if !init_data.check(data.config.telegram_bot_token.clone()) {
        return Err(ErrorUnauthorized("invalid web app data"));
    }
    let auth_data = init_data
        .0
        .clone()
        .into_auth_data(data.config.telegram_bot_token.clone())?;
    let cookie = Cookie::build(AUTH_COOKIE_NAME, serde_json::to_string(&auth_data)?)
        .max_age(Duration::DAY * 30)
        .same_site(SameSite::Lax)
        .secure(true)
        .http_only(true)
        .finish();

    Ok(HttpResponse::Ok()
        .cookie(cookie)
        .insert_header((header::LOCATION, "/"))
        .status(actix_web::http::StatusCode::TEMPORARY_REDIRECT)
        .finish())
}

use rust_embed::Embed;

#[derive(Embed)]
#[folder = "public-assets/"]
struct Asset;

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("css") => "text/css",
        Some("ico") => "image/x-icon",
        Some("js") => "text/javascript",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    }
}

fn handle_embedded_file(path: &str) -> HttpResponse {
    match Asset::get(path) {
        Some(content) => HttpResponse::Ok()
            .content_type(content_type(path))
            .insert_header(assets_cache_control_header())
            .body(content.data.into_owned()),
        None => HttpResponse::NotFound().body("404 Not Found"),
    }
}

#[actix_web::get("/favicon.ico")]
pub async fn favicon() -> impl Responder {
    handle_embedded_file("favicon.ico")
}

#[actix_web::get("/assets/{_:.*}")]
pub async fn asset_folder(path: web::Path<String>) -> impl Responder {
    handle_embedded_file(path.as_str())
}
