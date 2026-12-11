use crate::bot::not_found;
use db::StickerId;
use env::Env;
use telegram::UserId;

use super::{BotError, Telegram, UserError};
use crate::{
    Config,
    background_tasks::{LiftService, TagManagerService},
    services::Services,
};
use db::{ContinuousTag, Database, DialogState, TagCreator, User};
use std::sync::Arc;

#[derive(Clone)]
pub struct RequestContext<E: Env> {
    pub config: Arc<Config>,
    pub database: Database,
    pub tag_manager: TagManagerService,
    pub telegram: Telegram<E>,
    pub user: Arc<User>,
    pub lift: LiftService,
    pub services: Services<E>,
}

impl<E: Env> RequestContext<E> {
    #[must_use]
    pub fn can_tag_stickers(&self) -> bool {
        self.user.can_tag_stickers
    }

    #[must_use]
    pub fn can_tag_sets(&self) -> bool {
        self.user.can_tag_sets
    }

    pub fn user_id(&self) -> UserId {
        self.user.id
    }
    pub fn is_admin(&self) -> bool {
        self.user_id() == self.config.get_admin_user_id()
    }
    pub fn dialog_state(&self) -> DialogState {
        self.user.dialog_state.clone().unwrap_or_default()
    }
    pub fn tag_creator(&self) -> Result<TagCreator, UserError> {
        match self.dialog_state() {
            DialogState::TagCreator(state) => Ok(state),
            _ => Err(UserError::InvalidMode),
        }
    }
    pub fn continuous_tag(&self) -> Result<ContinuousTag, UserError> {
        match self.dialog_state() {
            DialogState::ContinuousTag(state) => Ok(state),
            _ => Err(UserError::InvalidMode),
        }
    }
    pub fn recommender(&self) -> Result<(Vec<StickerId>, Vec<StickerId>), UserError> {
        match self.dialog_state() {
            DialogState::StickerRecommender { positive_sticker_id, negative_sticker_id } => {
                Ok((positive_sticker_id, negative_sticker_id))
            }
            _ => Err(UserError::InvalidMode),
        }
    }
    pub fn is_continuous_tag_state(&self) -> bool {
        matches!(self.dialog_state(), DialogState::ContinuousTag { .. })
    }
    pub async fn with_updated_user(&self) -> Result<Self, BotError> {
        let mut new_context = self.clone();
        new_context.user = Arc::new(
            self.database
                .get_user_by_id(self.user.id)
                .await?
                .ok_or_else(|| not_found(format!("user {}", self.user.id)))?,
        );
        Ok(new_context)
    }
}
