use db::{Priority, Sticker, StickerId};
use env::Env;
use itertools::Itertools;
use search::Like;

use crate::bot::{BotError, RequestContext, UserError};

pub async fn recommend<E: Env>(
    request_context: &RequestContext<E>,
    positive: &[StickerId],
    negative: &[StickerId],
    limit: usize,
    offset: usize,
) -> Result<Vec<Sticker>, BotError> {
    let database = &request_context.database;
    let positive = database.get_sticker_file_ids_by_sticker_id(positive).await?;
    let negative = database.get_sticker_file_ids_by_sticker_id(negative).await?;
    if positive.is_empty() {
        return Ok(vec![]);
    }
    let examples = positive.iter().chain(&negative).cloned().collect_vec();
    let found = request_context
        .services
        .import
        .wait_for_vectors(&examples, Priority::Person, Some(request_context.user.id))
        .await?;
    if !positive.iter().any(|file| found.contains(file)) {
        return Err(UserError::VectorNotFound.into());
    }
    let like = Like::Stickers {
        positive: positive.iter().map(ToString::to_string).collect(),
        negative: negative.iter().map(ToString::to_string).collect(),
    };
    let blacklist = request_context.user.blacklist.clone().into_inner();
    Ok(request_context
        .services
        .edge
        .find_like(like, vec![], blacklist, vec![], limit, offset)
        .await?
        .ok_or(UserError::TryAgainLater)?)
}
