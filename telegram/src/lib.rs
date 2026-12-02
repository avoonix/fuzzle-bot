mod types;

use std::{
    collections::HashMap,
    future::{Future, IntoFuture},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use env::{Body, Clock, Env, Request, Transport, TransportError};
use serde::{Deserialize, Serialize, de::DeserializeOwned, de::IgnoredAny};

pub use types::*;

const RETRIES: usize = 3;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("invalid response to {method}: {source}")]
    Json {
        method: &'static str,
        source: serde_json::Error,
    },
    #[error("{method} failed: {description}")]
    Api {
        method: &'static str,
        description: String,
    },
    #[error("file download answered {0}")]
    Download(u16),
}

impl Error {
    pub fn is_query_too_old(&self) -> bool {
        matches!(self, Self::Api { description, .. } if description.starts_with("Bad Request: query is too old"))
    }

    pub const fn is_timeout(&self) -> bool {
        matches!(self, Self::Transport(TransportError::Timeout))
    }

    pub fn is_sticker_set_invalid(&self) -> bool {
        matches!(self, Self::Api { description, .. } if description == "Bad Request: STICKERSET_INVALID")
    }

    pub fn is_wrong_file_id(&self) -> bool {
        matches!(self, Self::Api { description, .. }
            if description == "Bad Request: wrong file_id or the file is temporarily unavailable" || description == "Bad Request: invalid file_id")
    }
}

pub trait Method: Serialize + Send + Sync {
    const NAME: &'static str;
    type Response: DeserializeOwned + Send;

    fn limited_chat(&self) -> Option<i64> {
        None
    }
}

#[derive(Deserialize)]
struct ApiResponse<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
    parameters: Option<ResponseParameters>,
}

#[derive(Deserialize)]
struct ResponseParameters {
    retry_after: Option<u64>,
}

#[derive(Clone)]
pub struct Client<E: Env> {
    env: E,
    url: Arc<str>,
    file_url: Arc<str>,
    limiter: Arc<Mutex<Limiter>>,
}

impl<E: Env> Client<E> {
    pub fn new(env: E, api_url: &str, token: &str) -> Self {
        Self {
            env,
            url: format!("{api_url}/bot{token}").into(),
            file_url: format!("{api_url}/file/bot{token}").into(),
            limiter: Arc::default(),
        }
    }

    pub async fn call<M: Method>(&self, method: &M) -> Result<M::Response, Error> {
        let json_error = |source| Error::Json { method: M::NAME, source };
        let body = Bytes::from(serde_json::to_vec(method).map_err(json_error)?);
        if let Some(chat) = method.limited_chat() {
            let now = self.env.clock().now();
            let at = self.limiter.lock().unwrap_or_else(std::sync::PoisonError::into_inner).reserve(chat, now);
            if let Ok(wait) = (at - now).to_std()
                && !wait.is_zero()
            {
                self.env.clock().sleep(wait).await;
            }
        }
        let mut attempt = 0;
        loop {
            let request = Request {
                body: Some(Body::json(body.clone())),
                ..Request::get(format!("{}/{}", self.url, M::NAME))
            };
            let response = self.env.transport().send(request).await?;
            let response: ApiResponse<M::Response> = serde_json::from_slice(&response.body).map_err(json_error)?;
            if response.ok
                && let Some(result) = response.result
            {
                return Ok(result);
            }
            match response.parameters.and_then(|p| p.retry_after) {
                Some(seconds) if attempt < RETRIES => {
                    attempt += 1;
                    self.env.clock().sleep(Duration::from_secs(seconds)).await;
                }
                _ => {
                    return Err(Error::Api {
                        method: M::NAME,
                        description: response.description.unwrap_or_default(),
                    });
                }
            }
        }
    }

    pub async fn download(&self, file_path: &str) -> Result<Bytes, Error> {
        let response = self.env.transport().send(Request::get(format!("{}/{file_path}", self.file_url))).await?;
        if response.status != 200 {
            return Err(Error::Download(response.status));
        }
        Ok(response.body)
    }

    pub fn get_sticker_set(&self, name: impl Into<String>) -> Call<'_, E, GetStickerSet> {
        self.prepare(GetStickerSet { name: name.into() })
    }

    pub fn get_file(&self, file_id: impl Into<String>) -> Call<'_, E, GetFile> {
        self.prepare(GetFile { file_id: file_id.into() })
    }

    pub fn send_message(&self, chat_id: i64, text: impl Into<String>) -> Call<'_, E, SendMessage> {
        self.prepare(SendMessage {
            chat_id,
            text: text.into(),
            parse_mode: "MarkdownV2",
            link_preview_options: None,
            options: SendOptions::default(),
        })
    }

    pub fn send_sticker(&self, chat_id: i64, sticker: impl Into<String>) -> Call<'_, E, SendSticker> {
        self.prepare(SendSticker {
            chat_id,
            sticker: sticker.into(),
            options: SendOptions::default(),
        })
    }

    pub fn edit_message_text(&self, chat_id: i64, message_id: i32, text: impl Into<String>) -> Call<'_, E, EditMessageText> {
        self.prepare(EditMessageText {
            chat_id,
            message_id,
            text: text.into(),
            parse_mode: "MarkdownV2",
            link_preview_options: None,
            reply_markup: None,
        })
    }

    pub fn edit_message_reply_markup(&self, chat_id: i64, message_id: i32, reply_markup: InlineKeyboardMarkup) -> Call<'_, E, EditMessageReplyMarkup> {
        self.prepare(EditMessageReplyMarkup {
            chat_id,
            message_id,
            reply_markup,
        })
    }

    pub fn answer_callback_query(&self, callback_query_id: impl Into<String>) -> Call<'_, E, AnswerCallbackQuery> {
        self.prepare(AnswerCallbackQuery {
            callback_query_id: callback_query_id.into(),
            text: None,
            show_alert: None,
        })
    }

    pub fn set_my_description(&self, description: impl Into<String>) -> Call<'_, E, SetMyDescription> {
        self.prepare(SetMyDescription { description: description.into() })
    }

    pub fn set_my_short_description(&self, short_description: impl Into<String>) -> Call<'_, E, SetMyShortDescription> {
        self.prepare(SetMyShortDescription {
            short_description: short_description.into(),
        })
    }

    pub fn create_new_sticker_set(&self, user_id: u64, name: impl Into<String>, title: impl Into<String>, sticker: InputSticker) -> Call<'_, E, CreateNewStickerSet> {
        self.prepare(CreateNewStickerSet {
            user_id,
            name: name.into(),
            title: title.into(),
            stickers: vec![sticker],
        })
    }

    pub fn add_sticker_to_set(&self, user_id: u64, name: impl Into<String>, sticker: InputSticker) -> Call<'_, E, AddStickerToSet> {
        self.prepare(AddStickerToSet {
            user_id,
            name: name.into(),
            sticker,
        })
    }

    const fn prepare<M: Method>(&self, method: M) -> Call<'_, E, M> {
        Call { client: self, method }
    }
}

#[derive(Default)]
struct Limiter {
    overall: DateTime<Utc>,
    chats: HashMap<i64, DateTime<Utc>>,
}

impl Limiter {
    fn reserve(&mut self, chat: i64, now: DateTime<Utc>) -> DateTime<Utc> {
        self.chats.retain(|_, next| *next > now);
        let overall = now.max(self.overall);
        self.overall = overall + TimeDelta::milliseconds(1000 / 30);
        let at = overall.max(self.chats.get(&chat).copied().unwrap_or(now));
        let per_chat = if chat < 0 { TimeDelta::seconds(3) } else { TimeDelta::seconds(1) };
        self.chats.insert(chat, at + per_chat);
        at
    }
}

pub struct Call<'a, E: Env, M> {
    client: &'a Client<E>,
    method: M,
}

impl<'a, E: Env, M: Method + 'a> IntoFuture for Call<'a, E, M> {
    type Output = Result<M::Response, Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { self.client.call(&self.method).await })
    }
}

#[derive(Debug, Default, Serialize)]
pub struct SendOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to_message_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_sending_without_reply: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disable_notification: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<ReplyMarkup>,
}

pub trait SendRequest {
    fn options(&mut self) -> &mut SendOptions;
}

impl<E: Env, M: SendRequest> Call<'_, E, M> {
    #[must_use]
    pub fn reply_markup(mut self, reply_markup: impl Into<ReplyMarkup>) -> Self {
        self.method.options().reply_markup = Some(reply_markup.into());
        self
    }

    #[must_use]
    pub fn reply_to_message_id(mut self, message_id: i32) -> Self {
        self.method.options().reply_to_message_id = Some(message_id);
        self
    }

    #[must_use]
    pub fn allow_sending_without_reply(mut self, allow: bool) -> Self {
        self.method.options().allow_sending_without_reply = Some(allow);
        self
    }

    #[must_use]
    pub fn disable_notification(mut self, disable: bool) -> Self {
        self.method.options().disable_notification = Some(disable);
        self
    }
}

#[derive(Debug, Serialize)]
pub struct LinkPreviewOptions {
    is_disabled: bool,
}

#[derive(Debug, Serialize)]
pub struct SendMessage {
    pub chat_id: i64,
    pub text: String,
    parse_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    link_preview_options: Option<LinkPreviewOptions>,
    #[serde(flatten)]
    pub options: SendOptions,
}

impl SendRequest for SendMessage {
    fn options(&mut self) -> &mut SendOptions {
        &mut self.options
    }
}

impl Method for SendMessage {
    const NAME: &'static str = "sendMessage";
    type Response = Message;

    fn limited_chat(&self) -> Option<i64> {
        Some(self.chat_id)
    }
}

impl<E: Env> Call<'_, E, SendMessage> {
    #[must_use]
    pub const fn disable_link_preview(mut self) -> Self {
        self.method.link_preview_options = Some(LinkPreviewOptions { is_disabled: true });
        self
    }
}

#[derive(Debug, Serialize)]
pub struct SendSticker {
    pub chat_id: i64,
    pub sticker: String,
    #[serde(flatten)]
    pub options: SendOptions,
}

impl SendRequest for SendSticker {
    fn options(&mut self) -> &mut SendOptions {
        &mut self.options
    }
}

impl Method for SendSticker {
    const NAME: &'static str = "sendSticker";
    type Response = Message;

    fn limited_chat(&self) -> Option<i64> {
        Some(self.chat_id)
    }
}

#[derive(Debug, Serialize)]
pub struct EditMessageText {
    pub chat_id: i64,
    pub message_id: i32,
    pub text: String,
    parse_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    link_preview_options: Option<LinkPreviewOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<InlineKeyboardMarkup>,
}

impl Method for EditMessageText {
    const NAME: &'static str = "editMessageText";
    type Response = IgnoredAny;
}

impl<E: Env> Call<'_, E, EditMessageText> {
    #[must_use]
    pub fn reply_markup(mut self, reply_markup: InlineKeyboardMarkup) -> Self {
        self.method.reply_markup = Some(reply_markup);
        self
    }

    #[must_use]
    pub const fn disable_link_preview(mut self) -> Self {
        self.method.link_preview_options = Some(LinkPreviewOptions { is_disabled: true });
        self
    }
}

#[derive(Debug, Serialize)]
pub struct EditMessageReplyMarkup {
    pub chat_id: i64,
    pub message_id: i32,
    pub reply_markup: InlineKeyboardMarkup,
}

impl Method for EditMessageReplyMarkup {
    const NAME: &'static str = "editMessageReplyMarkup";
    type Response = IgnoredAny;
}

#[derive(Debug, Serialize)]
pub struct AnswerCallbackQuery {
    pub callback_query_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    show_alert: Option<bool>,
}

impl Method for AnswerCallbackQuery {
    const NAME: &'static str = "answerCallbackQuery";
    type Response = IgnoredAny;
}

impl<E: Env> Call<'_, E, AnswerCallbackQuery> {
    #[must_use]
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.method.text = Some(text.into());
        self
    }

    #[must_use]
    pub const fn show_alert(mut self, show_alert: bool) -> Self {
        self.method.show_alert = Some(show_alert);
        self
    }
}

#[derive(Debug, Serialize)]
pub struct GetStickerSet {
    pub name: String,
}

impl Method for GetStickerSet {
    const NAME: &'static str = "getStickerSet";
    type Response = StickerSet;
}

#[derive(Debug, Serialize)]
pub struct GetFile {
    pub file_id: String,
}

impl Method for GetFile {
    const NAME: &'static str = "getFile";
    type Response = File;
}

#[derive(Debug, Serialize)]
pub struct SetMyDescription {
    pub description: String,
}

impl Method for SetMyDescription {
    const NAME: &'static str = "setMyDescription";
    type Response = IgnoredAny;
}

#[derive(Debug, Serialize)]
pub struct SetMyShortDescription {
    pub short_description: String,
}

impl Method for SetMyShortDescription {
    const NAME: &'static str = "setMyShortDescription";
    type Response = IgnoredAny;
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StickerFormat {
    Static,
    Animated,
    Video,
}

#[derive(Debug, Serialize)]
pub struct InputSticker {
    sticker: String,
    format: StickerFormat,
    emoji_list: Vec<String>,
    keywords: Vec<String>,
}

impl InputSticker {
    pub fn new(sticker: impl Into<String>, format: StickerFormat, emoji: impl Into<String>, keywords: &[String]) -> Self {
        let mut len = 0;
        let keywords = keywords
            .iter()
            .take_while(|keyword| {
                len += keyword.len();
                len < 64 // maximum combined keyword length
            })
            .cloned()
            .collect();
        Self {
            sticker: sticker.into(),
            format,
            emoji_list: vec![emoji.into()],
            keywords,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CreateNewStickerSet {
    pub user_id: u64,
    pub name: String,
    pub title: String,
    pub stickers: Vec<InputSticker>,
}

impl Method for CreateNewStickerSet {
    const NAME: &'static str = "createNewStickerSet";
    type Response = IgnoredAny;
}

#[derive(Debug, Serialize)]
pub struct AddStickerToSet {
    pub user_id: u64,
    pub name: String,
    pub sticker: InputSticker,
}

impl Method for AddStickerToSet {
    const NAME: &'static str = "addStickerToSet";
    type Response = IgnoredAny;
}

#[cfg(test)]
mod tests;
