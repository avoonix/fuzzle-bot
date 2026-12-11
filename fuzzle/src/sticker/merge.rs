use crate::bot::not_found;
use dedupe::same_image;
use itertools::Itertools;

use search::{Collection, EdgeIndex};

use crate::{
    bot::{InternalError, Telegram},
    embedding_models,
};

use db::{Database, Priority, StickerFileId, StickerId, StickerType};

use super::download::fetch_sticker_file;

#[tracing::instrument(skip(database, telegram), err(Debug))]
async fn get_sticker_file<E: env::Env>(
    database: Database,
    telegram: &Telegram<E>,
    sticker_id: &StickerId,
) -> Result<Vec<u8>, InternalError> {
    let sticker_a = database
        .get_sticker_by_id(sticker_id)
        .await?
        .ok_or_else(|| not_found(format!("sticker {sticker_id}")))?;
    let (buf, _) = fetch_sticker_file(sticker_a.telegram_file_identifier.clone(), telegram).await?;
    Ok(buf)
}

/// bump when `same_image` changes, so automerge judges the older pairs again
const DEDUPE_VERSION: u32 = 2;

#[must_use]
pub fn dedupe_method() -> String {
    format!("dedupe-{DEDUPE_VERSION}+{}", embedding_models::DUPLICATES.id)
}

/// false when Edge's index isn't ready and nothing was judged
#[tracing::instrument(skip(vector, database, edge, telegram))]
pub async fn automerge<E: env::Env>(
    sticker_id: &StickerId,
    vector: Vec<f32>,
    database: Database,
    edge: &EdgeIndex,
    telegram: &Telegram<E>,
) -> Result<bool, InternalError> {
    let Some(sticker) = database.get_sticker_by_id(sticker_id).await? else {
        return Ok(true);
    };
    if !edge.blocking(true, |edge| Ok(edge.similar_ready()))? {
        tracing::info!("edge index not ready, automerge postponed");
        return Ok(false);
    }
    let model = &embedding_models::DUPLICATES;
    let similar = edge
        .run(vec![], move |edge| edge.nearest_to(Collection::Stickers, model, vector, 11))
        .await?;
    let method = dedupe_method();
    let already_considered = database
        .get_all_merge_candidate_file_ids(&sticker.sticker_file_id, &method)
        .await?;
    let most_similar = similar
        .into_iter()
        .filter(|(file, score)| *score >= model.thresholds.duplicate_candidate && *file != *sticker.sticker_file_id)
        .map(|(file, _)| StickerFileId::from(file))
        .filter(|file| !already_considered.contains(file))
        .take(10)
        .collect_vec();
    let result = database
        .get_some_sticker_ids_for_sticker_file_ids(most_similar.clone())
        .await?;

    if result.is_empty() {
        return Ok(true);
    }

    let buf_a = get_sticker_file(database.clone(), telegram, sticker_id).await?;
    let Some(sticker_a_file) = database.get_sticker_file_by_sticker_id(sticker_id).await? else {
        return Ok(true);
    };
    for file_hash in most_similar {
        let Some(sticker) = result.iter().find(|r| r.sticker_file_id == file_hash) else {
            continue;
        };
        let sticker_id_b = sticker.sticker_id.clone();
        let Some(sticker_b_file) = database.get_sticker_file_by_sticker_id(&sticker_id_b).await? else {
            continue;
        };
        if sticker_b_file.sticker_type != StickerType::Static || sticker_a_file.id == sticker_b_file.id {
            continue;
        }
        let buf_b = get_sticker_file(database.clone(), telegram, &sticker_id_b).await?;
        let buf_a = buf_a.clone();

        let thread_span = tracing::info_span!("spawn_blocking_within_threshold").or_current();
        let within_thresholds =
            env::blocking(move || thread_span.in_scope(|| within_threshold(buf_a, buf_b))).await??;

        if within_thresholds {
            determine_canonical_sticker_and_merge(sticker_id.clone(), sticker_id_b, database).await?;
            return Ok(true);
        } else {
            database
                .add_or_modify_potential_merge(&sticker_a_file.id, &sticker_b_file.id, &method)
                .await?;
        }
    }
    Ok(true)
}

#[tracing::instrument(skip(buf_a, buf_b), err(Debug))]
fn within_threshold(buf_a: Vec<u8>, buf_b: Vec<u8>) -> anyhow::Result<bool> {
    let dynamic_image_a = image::load_from_memory(&buf_a)?;
    let dynamic_image_b = image::load_from_memory(&buf_b)?;
    Ok(same_image(&dynamic_image_a, &dynamic_image_b).unwrap_or_else(|e| {
        tracing::warn!(%e, "treated as not the same");
        false
    }))
}

#[tracing::instrument(skip(database))]
pub async fn determine_canonical_sticker_and_merge(
    sticker_id_a: StickerId,
    sticker_id_b: StickerId,
    database: Database,
) -> Result<(), InternalError> {
    let sticker_file_a = database
        .get_sticker_file_by_sticker_id(&sticker_id_a)
        .await?
        .ok_or_else(|| not_found(format!("file of sticker {sticker_id_a}")))?;
    let sticker_file_b = database
        .get_sticker_file_by_sticker_id(&sticker_id_b)
        .await?
        .ok_or_else(|| not_found(format!("file of sticker {sticker_id_b}")))?;
    let (canonical_file_id, duplicate_file_id) = if sticker_file_a.created_at < sticker_file_b.created_at {
        (&sticker_file_a.id, &sticker_file_b.id)
    } else {
        (&sticker_file_b.id, &sticker_file_a.id)
    };
    database
        .merge_stickers(canonical_file_id, duplicate_file_id, None)
        .await?;
    database
        .queue_set_rescores(
            vec![canonical_file_id.to_string()],
            embedding_models::SIGLIP2_SO400M.id,
            Priority::Maintenance,
        )
        .await?;
    Ok(())
}

// TODO: when creating stickers: check if sticker hash is in merged stickers; if it is, change the hash (and check again in loop)
