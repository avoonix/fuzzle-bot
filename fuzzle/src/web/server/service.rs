#![expect(clippy::same_name_method)]
use crate::bot::BotError;
use crate::bot::not_found;
use std::collections::HashSet;

use actix_web::{
    HttpResponse, Responder,
    http::header::{self, CacheControl, CacheDirective},
    web::{self, Path},
};
use itertools::Itertools;

use crate::{
    sticker::{create_sticker_thumbnail, fetch_sticker_file},
    web::shared::{AppState, HOUR, thumbnail_cache_control_header},
};

use db::{StickerId, StickerSetId};
use web::Data;

#[actix_web::get("/files/stickers/{sticker_id}/thumbnail.png")]
async fn sticker_files(sticker_id: Path<StickerId>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let sticker_id = sticker_id.into_inner();
    let file = data
        .database
        .get_sticker_file_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("file of sticker {sticker_id}")))?;
    if !data.blacklisted_files(vec![file.id.clone()]).await?.is_empty() {
        return Err(not_found(format!("sticker {sticker_id}")).into());
    }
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
    let stickers = data
        .without_blacklisted(data.database.get_all_stickers_in_set(&set_id).await?)
        .await?;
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
    let stickers_b = data
        .without_blacklisted(data.database.get_all_stickers_in_set(&set_id_b).await?)
        .await?;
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
