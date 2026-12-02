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
    bot::{BotError, InternalError}, database::{BanReason, BannedSticker, Sticker, StickerSet}, services::Services, sticker::{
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

#[derive(Deserialize)]
pub struct CreatorQuery {
    #[serde(rename = "userId")]
    user_id: UserId
}


#[actix_web::get("/api/unapproved-by-creator")]
#[tracing::instrument(skip(data, query))]
async fn unapproved_by_creator(data: Data<AppState>,
    Query(query): Query<CreatorQuery>,
) -> actix_web::Result<impl Responder> {
    let set = data.database.get_pending_sticker_sets_by_creator(100, 0, query.user_id).await?;
    Ok(actix_web::web::Json(
        set.into_iter()
            .map(|s| StickerSetPub::from(s))
            .collect_vec(),
    ))
}

#[actix_web::get("/api/pending-sets")]
#[tracing::instrument(skip(data))]
async fn get_pending_sets(data: Data<AppState>) -> actix_web::Result<impl Responder> {
    let set = data.database.get_pending_sticker_sets(100, 0).await?;
    Ok(actix_web::web::Json(
        set.into_iter()
            .map(|s| StickerSetPub::from(s))
            .collect_vec(),
    ))
}

#[actix_web::post("/api/sets/{set_id}/ban")]
#[tracing::instrument(skip(data))]
async fn ban_set(
    Path(set_id): Path<StickerSetId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    data.services.import.ban_sticker_set(&set_id).await?;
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

#[actix_web::post("/api/sets/{set_id}/approve")]
#[tracing::instrument(skip(data))]
async fn approve_set(
    Path(set_id): Path<StickerSetId>,
    data: Data<AppState>,
) -> actix_web::Result<impl Responder> {
    data.database
        .set_sticker_set_pending(&set_id, false)
        .await?;
    Ok(HttpResponse::Ok().finish())
}

#[derive(Serialize)]
struct BanRecommendationPub {
    matches: Vec<StickerWithSimilarityPub>,
    banned_sticker: StickerPub,
}

#[actix_web::get("/api/recommend-stickers-for-ban")]
#[tracing::instrument(skip(data))]
async fn recommend_stickers_for_ban(data: Data<AppState>) -> actix_web::Result<impl Responder> {
    let mut rec = vec![];
    for _ in 0..100 {
        let Some(banned_sticker) = data.database.get_random_banned_sticker().await? else {
            return Ok(actix_web::web::Json(vec![]))
        };
        let Some(clip_vector) = data.vector_db.get_banned_sticker_clip_vector(banned_sticker.sticker_file_id.clone()).await? else {
            tracing::info!(%banned_sticker.id, "no vector for sticker");
            continue;
        };
        let best_regular_matches = data
            .vector_db
            .find_stickers_given_vector(clip_vector, 100, 0, Some(0.8))
            .await?;

        let matches = resolve_file_hashes_to_sticker_ids_and_clean_up_unreferenced_files(
            data.database.clone(),
            data.vector_db.clone(),
            best_regular_matches,
        )
        .await?;

        let matches = data.services.similarity.matches_to_stickers(matches).await?;

        let matches = matches
            .into_iter()
            .map(|(s, similarity)| StickerWithSimilarityPub {
                sticker: StickerPub::from(s),
                similarity,
            })
            .collect_vec();
        
        if matches.is_empty() {
            continue;
        }
        
        rec.push(BanRecommendationPub {
            banned_sticker: banned_sticker.into(),
            matches,
        });
    }
    Ok(actix_web::web::Json(rec))
}


#[actix_web::post("/api/scan-all-stickers-for-bans")]
#[tracing::instrument(skip(data))]
async fn scan_all_stickers_for_bans(data: Data<AppState>) -> actix_web::Result<impl Responder> {
    tokio::task::spawn(
        async move {
            let result: Result<(), InternalError> = async {
                let mut next_offset = None;
                let mut completed = 0;
                loop {
                    let (stickers, new_next_offset) =
                        data.vector_db.scroll_stickers(100, next_offset).await?;
                    for (clip_vec, histogram_vec, file_id) in stickers {
                        let sticker = data.database.get_some_sticker_by_file_id(&file_id).await?;
                        if let Some(sticker) = sticker {
                            data.services
                                .import
                                .possibly_auto_ban_sticker(
                                    clip_vec,
                                    &sticker.id,
                                    &sticker.sticker_set_id,
                                )
                                .await?;
                        }
                        completed += 1;
                    }
                    tracing::info!(%completed, "scan batch progress");
                    if new_next_offset == None {
                        break;
                    } else {
                        next_offset = new_next_offset;
                    }
                }
                Ok(())
            }
            .await;
            match result {
                Ok(_) => tracing::info!("finished scan"),
                Err(err) => tracing::error!(error = %err, "periodic task error: {err:?}"),
            }
        }
        // .instrument(tracing::info_span!("scan_all_stickers_task")),
    );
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
