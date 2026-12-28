use crate::bot::BotError;
use crate::bot::not_found;
use std::collections::HashSet;

use actix_web::web::{Path, Query};
use actix_web::{
    HttpResponse, Responder,
    http::header,
    web::{self, Json},
};
use itertools::Itertools;
use serde::Deserialize;

use crate::{
    services::{Decision, Feed, PreviewKind, PreviewSettings, RankedFeed, Side, TagFeed},
    sticker::fetch_sticker_file,
    web::shared::{AppState, thumbnail_cache_control_header},
};

use db::{Category, StickerId};
use web::Data;

#[derive(Deserialize)]
pub struct TagQuery {
    search: String,
}

#[derive(serde::Serialize)]
pub struct TagPub {
    tag: String,
    category_name: Option<String>,
    category_color: Option<String>,
}

impl TagPub {
    fn from(tag: String, category: Option<Category>) -> Self {
        Self {
            tag,
            category_name: category.map(|c| c.to_human_name().to_string()),
            category_color: category.map(|c| c.to_color_name().to_string()),
        }
    }
}

#[actix_web::get("/api/tags")]
#[tracing::instrument(skip(data, query))]
async fn get_tags(data: Data<AppState>, Query(query): Query<TagQuery>) -> Result<impl Responder, BotError> {
    let suggested_tags = data
        .tag_manager
        .find_tags(&query.search.split(" ").map(|s| s.to_string()).collect_vec())
        .await?
        .into_iter()
        .take(20)
        .collect_vec();
    Ok(actix_web::web::Json(
        suggested_tags
            .into_iter()
            .map(|s| TagPub::from(s.clone(), data.tag_manager.get_category(&s)))
            .collect_vec(),
    ))
}

#[derive(Deserialize)]
struct SimilarBody {
    side: Side,
    exclude: HashSet<String>,
}

#[derive(Deserialize)]
struct FeedBody {
    feed: Feed,
    before: Option<(String, String)>,
    exclude: Vec<String>,
}

#[actix_web::post("/api/feed/next")]
#[tracing::instrument(skip(data, body))]
async fn feed_next(body: Json<FeedBody>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let body = body.into_inner();
    Ok(Json(
        data.services
            .import
            .feed_next(body.feed, body.before, body.exclude)
            .await?,
    ))
}

#[actix_web::get("/api/feed/item/{file}")]
#[tracing::instrument(skip(data))]
async fn feed_item(file: Path<String>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let file = file.into_inner();
    Ok(Json(data.services.import.feed_file(&file).await?))
}

#[derive(Deserialize, Debug)]
struct SetQuery {
    name: String,
}

#[actix_web::get("/api/feed/set")]
#[tracing::instrument(skip(data))]
async fn feed_set(Query(query): Query<SetQuery>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    Ok(Json(data.services.import.feed_set(&query.name).await?))
}

#[actix_web::get("/api/feed/ranked/{feed}")]
#[tracing::instrument(skip(data))]
async fn feed_ranked(feed: Path<RankedFeed>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    Ok(Json(data.services.import.feed_ranked(feed.into_inner()).await?))
}

#[actix_web::post("/api/feed/{file}/similar")]
#[tracing::instrument(skip(data, body))]
async fn feed_similar(
    file: Path<String>,
    body: Json<SimilarBody>,
    data: Data<AppState>,
) -> Result<impl Responder, BotError> {
    let file = file.into_inner();
    let body = body.into_inner();
    Ok(Json(
        data.services
            .import
            .feed_similar(&file, body.side, body.exclude.into_iter().collect())
            .await?,
    ))
}

#[derive(Deserialize)]
struct ConfirmBody {
    decisions: Vec<(String, Decision)>,
}

#[actix_web::post("/api/feed/confirm")]
#[tracing::instrument(skip(data, body))]
async fn feed_confirm(body: Json<ConfirmBody>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    data.services.import.confirm_triage(body.into_inner().decisions).await?;
    Ok(Json(()))
}

#[derive(Deserialize, Debug)]
struct PreviewQuery {
    kind: Option<PreviewKind>,
    model_votes: bool,
    sure_no: bool,
    min_votes: i64,
    tag: Option<String>,
}

#[actix_web::get("/api/model-preview")]
#[tracing::instrument(skip(data))]
async fn model_preview(data: Data<AppState>, Query(query): Query<PreviewQuery>) -> Result<impl Responder, BotError> {
    let settings = PreviewSettings {
        model_votes: query.model_votes,
        sure_no: query.sure_no,
        min_votes: query.min_votes,
    };
    Ok(Json(
        data.services
            .import
            .model_preview(query.kind, settings, query.tag.filter(|tag| !tag.is_empty()))
            .await?,
    ))
}

#[derive(Deserialize)]
struct TagFeedBody {
    feed: TagFeed,
    before: Option<(String, String)>,
    exclude: Vec<String>,
}

#[actix_web::post("/api/tag-feed/next")]
#[tracing::instrument(skip(data, body))]
async fn tag_feed_next(body: Json<TagFeedBody>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let body = body.into_inner();
    Ok(Json(
        data.services
            .import
            .tag_feed_next(body.feed, body.before, body.exclude, data.tag_manager.clone(), data.lift_service.clone())
            .await?,
    ))
}

#[actix_web::get("/api/tag-feed/item/{file}")]
#[tracing::instrument(skip(data))]
async fn tag_feed_item(file: Path<String>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let file = file.into_inner();
    Ok(Json(
        data.services
            .import
            .tag_feed_file(&file, data.tag_manager.clone(), data.lift_service.clone())
            .await?,
    ))
}

#[derive(Deserialize)]
struct TagVoteBody {
    tag: String,
    vote: Option<bool>,
}

#[actix_web::post("/api/tag-feed/{file}/vote")]
#[tracing::instrument(skip(data, body))]
async fn tag_feed_vote(
    file: Path<String>,
    body: Json<TagVoteBody>,
    data: Data<AppState>,
) -> Result<impl Responder, BotError> {
    let file = file.into_inner();
    let body = body.into_inner();
    Ok(Json(
        data.services
            .import
            .tag_feed_vote(&file, body.tag, body.vote, data.tag_manager.clone(), data.lift_service.clone())
            .await?,
    ))
}

#[actix_web::post("/api/retrain")]
#[tracing::instrument(skip(data))]
async fn retrain(data: Data<AppState>) -> Result<impl Responder, BotError> {
    if !data.services.model.request_retrain() {
        return Ok(HttpResponse::Conflict().body("a training run is going"));
    }
    Ok(HttpResponse::Ok().json(data.services.model.retrain_status()))
}

#[actix_web::get("/api/retrain")]
#[tracing::instrument(skip(data))]
async fn retrain_status(data: Data<AppState>) -> Result<impl Responder, BotError> {
    Ok(Json(data.services.model.retrain_status()))
}

#[actix_web::get("/api/banned-sticker/{sticker_id}/thumbnail.png")]
#[tracing::instrument(skip(data))]
async fn get_banned_sticker_thumbnail(
    sticker_id: Path<StickerId>,
    data: Data<AppState>,
) -> Result<impl Responder, BotError> {
    let sticker_id = sticker_id.into_inner();
    let sticker = data
        .database
        .get_banned_sticker_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("banned sticker {sticker_id}")))?;
    let file_id = sticker
        .thumbnail_file_id
        .ok_or_else(|| not_found(format!("thumbnail of banned sticker {sticker_id}")))?;
    let (buf, _) = fetch_sticker_file(file_id, &data.services.bot_api).await?;
    Ok(HttpResponse::Ok()
        .insert_header(thumbnail_cache_control_header())
        .insert_header(header::ContentType::png())
        .body(buf))
}
