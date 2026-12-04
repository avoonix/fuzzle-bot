use std::collections::HashSet;

use actix_web::{
    HttpRequest, HttpResponse, Responder,
    cookie::{Cookie, SameSite, time::Duration},
    error::{ErrorInternalServerError, ErrorNotFound},
    get,
    http::header,
    web::{self, Json},
};
use actix_web_lab::{
    extract::{Path, Query},
    header::{CacheControl, CacheDirective},
};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tracing::Instrument;
use telegram::UserId;

use crate::{
    bot::{BotError, InternalError}, database::{BanReason, BannedSticker, Sticker, StickerSet, TriageSource}, services::{Decision, PreviewKind, PreviewSettings, Services}, sticker::{
        create_historgram_image, create_sticker_thumbnail, fetch_sticker_file, resolve_file_hashes_to_sticker_ids_and_clean_up_unreferenced_files,
    }, tags::Category, util::{Required, StickerId, StickerSetId}, web::shared::{AppState, thumbnail_cache_control_header}
};
use web::Data;

#[derive(serde::Serialize)]
struct StickerSetPub {
    id: StickerSetId,
    title: Option<String>,
}

impl From<StickerSet> for StickerSetPub {
    fn from(value: StickerSet) -> Self {
        Self {
            id: value.id,
            title: value.title,
        }
    }
}

#[derive(serde::Serialize)]
struct StickerPub {
    id: StickerId,
    set_id: StickerSetId,
}

#[derive(serde::Serialize)]
struct StickerWithSimilarityPub {
    #[serde(flatten)]
    sticker: StickerPub,
    similarity: f32,
}

impl From<Sticker> for StickerPub {
    fn from(value: Sticker) -> Self {
        Self {
            id: value.id,
            set_id: value.sticker_set_id,
        }
    }
}

impl From<BannedSticker> for StickerPub {
    fn from(value: BannedSticker) -> Self {
        Self {
            id: value.id,
            set_id: value.sticker_set_id,
        }
    }
}

#[derive(Deserialize)]
pub struct TagQuery {
    search: String
}

#[derive(serde::Serialize)]
pub struct TagPub {
    tag: String,
    category_name: Option<String>,
    category_color: Option<String>
}

impl TagPub {
    fn from(tag: String, category: Option<Category>) -> Self {
        Self {
            tag,
            category_name: category.map(|c|c.to_human_name().to_string()),
            category_color: category.map(|c| c.to_color_name().to_string()),
        }
    }
}

#[actix_web::get("/api/tags")]
#[tracing::instrument(skip(data, query))]
async fn get_tags(data: Data<AppState>,
    Query(query): Query<TagQuery>,
) -> actix_web::Result<impl Responder> {
    let suggested_tags = data
        .tag_manager
        .find_tags(
            &query
                .search
                .split(" ")
                .map(|s| s.to_string())
                .collect_vec(),
        )
        .await?
        .into_iter()
        .take(20)
        .collect_vec();
    Ok(actix_web::web::Json(
        suggested_tags.into_iter()
            .map(|s| TagPub::from(s.clone(), data.tag_manager.get_category(&s)))
            .collect_vec(),
    ))
}

#[actix_web::post("/api/sets/{set_id}/ban")]
#[tracing::instrument(skip(data))]
async fn ban_set(
    Path(set_id): Path<StickerSetId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    data.services.import.ban_sticker_set(&set_id, BanReason::Manual).await?;
    Ok(HttpResponse::Ok().finish())
}

#[actix_web::post("/api/sets/{set_id}/unban")]
#[tracing::instrument(skip(data))]
async fn unban_set(
    Path(set_id): Path<StickerSetId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    data.services.import.unban_sticker_set(&set_id).await?;
    Ok(HttpResponse::Ok().finish())
}

#[derive(Deserialize)]
struct StickerBanBody {
    clip_max_match_distance: f32,
}

#[actix_web::get("/api/stickers/{sticker_id}/similar")]
#[tracing::instrument(skip(data))]
async fn get_similar_stickers(
    Path(sticker_id): Path<StickerId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    let (matches, _) = data
        .services
        .similarity
        .find_similar_stickers(
            sticker_id,
            crate::inline::SimilarityAspect::Embedding,
            100,
            0,
        )
        .await?;
    let result = data
        .services
        .similarity
        .matches_to_stickers(matches)
        .await?;
    Ok(actix_web::web::Json(
        result
            .into_iter()
            .map(|(s, similarity)| StickerWithSimilarityPub {
                sticker: StickerPub::from(s),
                similarity,
            })
            .collect_vec(),
    ))
}

#[actix_web::post("/api/stickers/{sticker_id}/ban")]
#[tracing::instrument(skip(data, body))]
async fn ban_sticker(
    Path(sticker_id): Path<StickerId>,
    body: Json<StickerBanBody>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    data.services
        .import
        .ban_sticker(&sticker_id, body.clip_max_match_distance, BanReason::Manual)
        .await?;
    Ok(HttpResponse::Ok().finish())
}

#[actix_web::post("/api/stickers/{sticker_id}/unban")]
#[tracing::instrument(skip(data))]
async fn unban_sticker(
    Path(sticker_id): Path<StickerId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    data.services.import.unban_sticker(&sticker_id).await?;
    Ok(HttpResponse::Ok().finish())
}

#[actix_web::get("/api/sets/{set_id}/stickers")]
#[tracing::instrument(skip(data))]
async fn get_stickers_in_set(
    Path(set_id): Path<StickerSetId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    let sticker_set = data.database.get_sticker_set_by_id(&set_id).await?;
    if sticker_set.is_none() {
        return Err(InternalError::UnexpectedNone {
            type_name: "sticker set".to_string(),
        }
        .into()); // TODO: do not use that error
    }
    let stickers = data.database.get_all_stickers_in_set(&set_id).await?;
    Ok(actix_web::web::Json(
        stickers
            .into_iter()
            .map(|s| StickerPub::from(s))
            .collect_vec(),
    ))
}

#[derive(Deserialize, Debug)]
struct TriageQuery {
    source: TriageSource,
}

#[actix_web::get("/api/triage")]
#[tracing::instrument(skip(data))]
async fn triage_batch(data: Data<AppState>, Query(query): Query<TriageQuery>) -> actix_web::Result<impl Responder> {
    Ok(Json(data.services.import.triage_batch(query.source).await?))
}

#[actix_web::get("/api/triage/{file}/neighbours")]
#[tracing::instrument(skip(data))]
async fn triage_neighbours(Path(file): Path<String>, data: Data<AppState>) -> actix_web::Result<impl Responder> {
    Ok(Json(data.services.import.triage_neighbours(&file).await?))
}

#[derive(Deserialize)]
struct NearestBody {
    exclude: HashSet<String>,
}

#[actix_web::post("/api/triage/{file}/nearest")]
#[tracing::instrument(skip(data, body))]
async fn triage_nearest(Path(file): Path<String>, body: Json<NearestBody>, data: Data<AppState>) -> actix_web::Result<impl Responder> {
    Ok(Json(data.services.import.nearest_undecided(&file, body.into_inner().exclude.into_iter().collect()).await?))
}

#[derive(Deserialize)]
struct ConfirmBody {
    decisions: Vec<(String, Decision)>,
}

#[actix_web::post("/api/triage/confirm")]
#[tracing::instrument(skip(data, body))]
async fn triage_confirm(body: Json<ConfirmBody>, data: Data<AppState>) -> actix_web::Result<impl Responder> {
    data.services.import.confirm_triage(body.into_inner().decisions).await?;
    Ok(HttpResponse::Ok().finish())
}

#[derive(Deserialize, Debug)]
struct PreviewQuery {
    kind: Option<PreviewKind>,
    model_votes: bool,
    sure_no: bool,
    min_votes: i64,
    classifier: bool,
    tag: Option<String>,
}

#[actix_web::get("/api/model-preview")]
#[tracing::instrument(skip(data))]
async fn model_preview(data: Data<AppState>, Query(query): Query<PreviewQuery>) -> actix_web::Result<impl Responder> {
    let settings = PreviewSettings { model_votes: query.model_votes, sure_no: query.sure_no, min_votes: query.min_votes, classifier: query.classifier };
    Ok(Json(data.services.import.model_preview(query.kind, settings, query.tag.filter(|tag| !tag.is_empty())).await?))
}

#[actix_web::get("/api/tag-check")]
#[tracing::instrument(skip(data))]
async fn tag_check(data: Data<AppState>) -> actix_web::Result<impl Responder> {
    Ok(Json(data.services.import.tag_check_batch(data.tag_manager.clone()).await?))
}

#[derive(Deserialize)]
struct TagCheckBody {
    decisions: Vec<(String, String, bool)>,
}

#[actix_web::post("/api/tag-check/confirm")]
#[tracing::instrument(skip(data, body))]
async fn tag_check_confirm(body: Json<TagCheckBody>, data: Data<AppState>) -> actix_web::Result<impl Responder> {
    data.services.import.confirm_tag_check(body.into_inner().decisions).await?;
    Ok(HttpResponse::Ok().finish())
}

#[derive(Deserialize)]
pub struct BannedStickersQuery {
    offset: i64,
    #[serde(rename = "autoBan")]
    auto_ban: bool,
}

#[actix_web::get("/api/banned-stickers")]
#[tracing::instrument(skip(data, filter))]
async fn get_banned_stickers(data: Data<AppState>,
    Query(filter): Query<BannedStickersQuery>,
) -> actix_web::Result<impl Responder> {
    let ban_reason = if filter.auto_ban {
        BanReason::Automatic
    } else {
        BanReason::Manual
    };
    let stickers = data.database.get_banned_stickers(100, filter.offset, ban_reason).await?;
    Ok(actix_web::web::Json(
        stickers
            .into_iter()
            .map(|s| StickerPub::from(s))
            .collect_vec(),
    ))
}

#[actix_web::get("/api/banned-sticker/{sticker_id}/thumbnail.png")]
#[tracing::instrument(skip(data))]
async fn get_banned_sticker_thumbnail(
    Path(sticker_id): Path<StickerId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    // TODO: deduplicate from other public service
    let sticker = data
        .database
        .get_banned_sticker_by_sticker_id(&sticker_id)
        .await?
        .required()?;
    let file_id = sticker.thumbnail_file_id.required()?;
    let (buf, _) = fetch_sticker_file(file_id, &data.services.bot_api).await?;
    Ok(HttpResponse::Ok()
        .insert_header(thumbnail_cache_control_header())
        .insert_header(header::ContentType::png())
        .body(buf))
}
