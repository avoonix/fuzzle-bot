use std::{collections::HashMap, io::Cursor};

use dedupe::same_image;
use image::{GenericImageView, Rgba, RgbaImage};
use itertools::Itertools;
use serde::{Deserialize, Serialize};

use search::{Collection, EdgeIndex};

use crate::{
    bot::{InternalError, Telegram},
    embedding_models,
    database::{
Database, StickerType
    },
    util::{Required, StickerFileId, StickerId},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StickerSetDto {
    pub id: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StickerMergeInfos {
    pub can_be_merged: bool,
    pub embedding_similarity: f32,
    pub sticker_a: StickerMergeInfo,
    pub sticker_b: StickerMergeInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StickerMergeInfo {
    pub days_known: i64,
    pub instance_count: i64,
    pub sticker_sets: Vec<StickerSetDto>,
}

use super::download::fetch_sticker_file;

#[tracing::instrument(skip(database, telegram), err(Debug))]
async fn get_sticker_file<E: env::Env>(
    database: Database,
    telegram: &Telegram<E>,
    sticker_id: &StickerId,
) -> Result<Vec<u8>, InternalError> {
    let sticker_a = database.get_sticker_by_id(sticker_id).await?.required()?;
    let (buf, _) = fetch_sticker_file(sticker_a.telegram_file_identifier.clone(), telegram).await?;
    Ok(buf)
}

/// bump when `same_image` changes
const DEDUPE_VERSION: u32 = 1;

#[must_use]
pub fn dedupe_method() -> String {
    format!("dedupe-{DEDUPE_VERSION}+{}", embedding_models::DUPLICATES.id)
}

#[tracing::instrument(skip(vector, database, edge, telegram))]
pub async fn automerge<E: env::Env>(
    sticker_id: &StickerId,
    vector: Vec<f32>,
    database: Database,
    edge: &EdgeIndex,
    telegram: &Telegram<E>,
) -> Result<(), InternalError> {
    let Some(sticker) = database.get_sticker_by_id(sticker_id).await? else {
        return Ok(());
    };
    if !edge.blocking(true, |edge| Ok(edge.similar_ready()))? {
        tracing::info!("edge index not ready, skipping automerge");
        return Ok(());
    }
    let model = &embedding_models::DUPLICATES;
    let similar = edge.run(vec![], move |edge| edge.nearest_to(Collection::Stickers, model, vector, 11)).await?;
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
        return Ok(());
    }

    let buf_a = get_sticker_file(database.clone(), telegram, sticker_id).await?;
    let Some(sticker_a_file) = database.get_sticker_file_by_sticker_id(sticker_id).await? else {
        return Ok(());
    };
    for file_hash in most_similar {
        let Some(sticker) = result.iter().find(|r| r.sticker_file_id == file_hash) else {
            continue;
        };
        let sticker_id_b = sticker.sticker_id.clone();
        let Some(sticker_b_file) = database.get_sticker_file_by_sticker_id(&sticker_id_b).await?
        else {
            continue;
        };
        if sticker_b_file.sticker_type != StickerType::Static || sticker_a_file.id == sticker_b_file.id {
            continue;
        }
        let buf_b = get_sticker_file(database.clone(), telegram, &sticker_id_b).await?;
        let buf_a = buf_a.clone();
        

        let thread_span =
            tracing::info_span!("spawn_blocking_within_threshold").or_current();
        let within_thresholds = tokio::task::spawn_blocking(move || thread_span.in_scope(|| within_threshold(buf_a, buf_b))).await??;
        
        if within_thresholds {
            return determine_canonical_sticker_and_merge(
                sticker_id.clone(),
                sticker_id_b,
                database,
            )
            .await;
        } else {
            database
                .add_or_modify_potential_merge(
                    &sticker_a_file.id,
                    &sticker_b_file.id,
                    &method,
                )
                .await?;
        }
    }
    Ok(())
}

#[tracing::instrument(skip(buf_a, buf_b), err(Debug))]
fn within_threshold(buf_a: Vec<u8>, buf_b: Vec<u8>) -> anyhow::Result<bool> {
    let cloned = buf_a.clone();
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
        .required()?;
    let sticker_file_b = database
        .get_sticker_file_by_sticker_id(&sticker_id_b)
        .await?
        .required()?;
    let (canonical_file_id, duplicate_file_id) =
        if sticker_file_a.created_at < sticker_file_b.created_at {
            (&sticker_file_a.id, &sticker_file_b.id)
        } else {
            (&sticker_file_b.id, &sticker_file_a.id)
        };
    database
        .merge_stickers(canonical_file_id, duplicate_file_id, None)
        .await?;
    Ok(())
}

// - after inserting new sticker in qdrant: check if inserted sticker is not animated + check if both histogram and embedding similarities are >.99
//     - if they are, download both full sticker images
//     - check if the dimensions are identical
//     - iterate over all pixels and check if all differences are below <the green color in the merge image diff tool> and also count the
//         number of pixels above that threshold - for now just output that number; then see how high that number for almost identical images is, and
//         allow merge if it is below a threshold

// pub async fn merge_stickers(canonical_sticker_id: String, duplicate_sticker_id: String) -> Result<(), BotError> {

// // begin transaction
// // insert file hashes in a "merged_stickers" table
// // merge all tags
// // delete one of the sticker files
// // end transaction
// }

// TODO: when creating stickers: check if sticker hash is in merged stickers; if it is, change the hash (and check again in loop)
