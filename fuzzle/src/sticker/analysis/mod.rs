mod measures;

use itertools::Either;
pub use measures::Match;

use crate::{bot::BotError, database::Database, embedding_models, inference::Inference};

use crate::qdrant::StickerMatch;
use crate::qdrant::VectorDatabase;

pub async fn find_with_text_embedding<E: env::Env>(
    database: Database,
    text: String,
    vector_db: VectorDatabase,
    inference: &Inference<E>,
    limit: usize,
    offset: usize,
) -> Result<(Vec<Match>, usize), BotError> {
    let query_embedding = inference.text(&embedding_models::FREE_TEXT_SEARCH, text).await?;

    let file_hashes = vector_db
        .find_stickers_given_vector(query_embedding.into(), limit as u64, offset as u64, None)
        .await?;
    let len = file_hashes.len();
    Ok((
        resolve_file_hashes_to_sticker_ids_and_clean_up_unreferenced_files(database, vector_db, file_hashes).await?,
        len,
    ))
}

#[tracing::instrument(skip(database))]
pub async fn resolve_file_hashes_to_sticker_ids_and_clean_up_unreferenced_files(
    database: Database,
    vector_db: VectorDatabase,
    file_hashes: Vec<StickerMatch>,
) -> Result<Vec<Match>, BotError> {
    let file_hashes_ = file_hashes.iter().map(|r| r.file_hash.clone()).collect_vec();
    // TODO: add score

    use itertools::Itertools;

    let result = database
        .get_some_sticker_ids_for_sticker_file_ids(file_hashes_.clone())
        .await?;
    let (result, unreferenced_file_ids): (Vec<_>, Vec<_>) = file_hashes.into_iter().partition_map(|file_id| {
        result
            .iter()
            .find(|r| r.sticker_file_id == file_id.file_hash)
            .map(|r| {
                Either::Left(Match {
                    distance: file_id.score,
                    sticker_id: r.sticker_id.clone(),
                })
            })
            .unwrap_or_else(|| Either::Right(file_id.file_hash))
    });
    if !unreferenced_file_ids.is_empty() {
        tokio::spawn(async move {
            let result = vector_db.delete_stickers(unreferenced_file_ids).await;
            match result {
                Ok(_) => {}
                Err(err) => tracing::error!("unreferenced file cleanup error: {err:?}"),
            }
        });
    }

    Ok(result)
}
