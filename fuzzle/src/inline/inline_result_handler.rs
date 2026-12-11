use crate::bot::{InternalError, RequestContext};
use env::Env;
use telegram::ChosenInlineResult;

use super::result_id::InlineQueryResultId;

#[tracing::instrument(skip(request_context, q), err(Debug))]
pub async fn inline_result_handler<E: Env>(
    q: ChosenInlineResult,
    request_context: RequestContext<E>,
) -> Result<(), InternalError> {
    let result = InlineQueryResultId::try_from(q.result_id)?;
    match result {
        InlineQueryResultId::Sticker(sticker_unique_id) => {
            request_context
                .database
                .add_recently_used_sticker(request_context.user.id, &sticker_unique_id)
                .await?;
        }
        InlineQueryResultId::Tag(_) => {}
        InlineQueryResultId::Emoji(_) => {}
        InlineQueryResultId::User(_) => {}
        InlineQueryResultId::Other(_) => {}
    }

    Ok(())
}
