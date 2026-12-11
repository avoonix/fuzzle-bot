mod ids;
mod types;
mod update;

use std::{
    collections::HashMap,
    future::{Future, IntoFuture},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use env::{Body, Clock, Env, Request, Rng, Transport, TransportError};
use serde::{Deserialize, Serialize, de::DeserializeOwned, de::IgnoredAny};

pub use ids::*;
pub use types::*;
pub use update::*;

const RETRIES: usize = 3;

#[derive(Debug, thiserror::Error)]
pub enum TelegramError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("invalid response to {method}: {source}")]
    Json {
        method: &'static str,
        source: serde_json::Error,
    },
    #[error("{method} failed: {description}")]
    Api { method: &'static str, description: String },
    #[error("file download answered {0}")]
    Download(u16),
    #[error("{method} failed: request too large")]
    TooLarge { method: &'static str },
}

impl TelegramError {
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
    const RETRY: bool = true;
    type Response: DeserializeOwned + Send;

    fn limited_chat(&self) -> Option<ChatId> {
        None
    }

    fn document(&self) -> Option<&InputFile> {
        None
    }

    fn timeout(&self) -> Option<Duration> {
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
    pub const fn env(&self) -> &E {
        &self.env
    }

    pub fn new(env: E, api_url: &str, token: &str) -> Self {
        Self {
            env,
            url: format!("{api_url}/bot{token}").into(),
            file_url: format!("{api_url}/file/bot{token}").into(),
            limiter: Arc::default(),
        }
    }

    pub async fn call<M: Method>(&self, method: &M) -> Result<M::Response, TelegramError> {
        let json_error = |source| TelegramError::Json { method: M::NAME, source };
        let body = self.body(method).map_err(json_error)?;
        if let Some(chat) = method.limited_chat() {
            let now = self.env.clock().now();
            let at = self
                .limiter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reserve(chat, now);
            if let Ok(wait) = (at - now).to_std()
                && !wait.is_zero()
            {
                self.env.clock().sleep(wait).await;
            }
        }
        let mut attempt = 0;
        loop {
            let request = Request {
                body: Some(body.clone()),
                timeout: method.timeout(),
                ..Request::get(format!("{}/{}", self.url, M::NAME))
            };
            let response = self.env.transport().send(request).await?;
            if response.status == 413 {
                return Err(TelegramError::TooLarge { method: M::NAME });
            }
            let response: ApiResponse<M::Response> = serde_json::from_slice(&response.body).map_err(json_error)?;
            if response.ok
                && let Some(result) = response.result
            {
                return Ok(result);
            }
            match response.parameters.and_then(|p| p.retry_after) {
                Some(seconds) if M::RETRY && attempt < RETRIES => {
                    attempt += 1;
                    self.env.clock().sleep(Duration::from_secs(seconds)).await;
                }
                _ => {
                    return Err(TelegramError::Api {
                        method: M::NAME,
                        description: response.description.unwrap_or_default(),
                    });
                }
            }
        }
    }

    fn body<M: Method>(&self, method: &M) -> Result<Body, serde_json::Error> {
        let Some(file) = method.document() else {
            return Ok(Body::json(serde_json::to_vec(method)?.into()));
        };
        let boundary = format!("{:016x}{:016x}", self.env.rng().next_u64(), self.env.rng().next_u64());
        let mut bytes = vec![];
        for (name, value) in serde_json::to_value(method)?.as_object().into_iter().flatten() {
            let value = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            bytes.extend(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                    .as_bytes(),
            );
        }
        bytes.extend(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"document\"; filename=\"{}\"\r\n\r\n",
                file.name
            )
            .as_bytes(),
        );
        bytes.extend(&file.bytes);
        bytes.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
        Ok(Body {
            content_type: format!("multipart/form-data; boundary={boundary}"),
            bytes: bytes.into(),
        })
    }

    pub async fn download(&self, file_path: &str) -> Result<Bytes, TelegramError> {
        let response = self
            .env
            .transport()
            .send(Request::get(format!("{}/{file_path}", self.file_url)))
            .await?;
        if response.status != 200 {
            return Err(TelegramError::Download(response.status));
        }
        Ok(response.body)
    }

    pub fn get_sticker_set(&self, name: impl Into<String>) -> Call<'_, E, GetStickerSet> {
        self.prepare(GetStickerSet { name: name.into() })
    }

    pub const fn get_file(&self, file_id: TelegramFileId) -> Call<'_, E, GetFile> {
        self.prepare(GetFile { file_id })
    }

    pub const fn get_updates(&self, offset: i64, timeout: u32) -> Call<'_, E, GetUpdates> {
        self.prepare(GetUpdates {
            offset,
            timeout,
            allowed_updates: &["message", "callback_query", "inline_query", "chosen_inline_result"],
        })
    }

    pub const fn delete_webhook(&self) -> Call<'_, E, DeleteWebhook> {
        self.prepare(DeleteWebhook {})
    }

    pub fn send_message(&self, chat_id: ChatId, text: impl Into<String>) -> Call<'_, E, SendMessage> {
        self.prepare(SendMessage {
            chat_id,
            text: text.into(),
            parse_mode: "MarkdownV2",
            link_preview_options: None,
            options: SendOptions::default(),
        })
    }

    pub fn send_message_draft(
        &self,
        chat_id: ChatId,
        draft_id: i64,
        text: impl Into<String>,
    ) -> Call<'_, E, SendMessageDraft> {
        self.prepare(SendMessageDraft {
            chat_id,
            draft_id,
            text: text.into(),
            parse_mode: "MarkdownV2",
        })
    }

    pub const fn send_document(
        &self,
        chat_id: ChatId,
        document: InputFile,
        caption: Option<String>,
    ) -> Call<'_, E, SendDocument> {
        self.prepare(SendDocument {
            chat_id,
            document,
            caption,
            parse_mode: "MarkdownV2",
            disable_content_type_detection: None,
        })
    }

    pub fn send_sticker(&self, chat_id: ChatId, sticker: TelegramFileId) -> Call<'_, E, SendSticker> {
        self.prepare(SendSticker {
            chat_id,
            sticker,
            options: SendOptions::default(),
        })
    }

    pub fn edit_message_text(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        text: impl Into<String>,
    ) -> Call<'_, E, EditMessageText> {
        self.prepare(EditMessageText {
            chat_id,
            message_id,
            text: text.into(),
            parse_mode: "MarkdownV2",
            link_preview_options: None,
            reply_markup: None,
        })
    }

    pub const fn edit_message_reply_markup(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        reply_markup: InlineKeyboardMarkup,
    ) -> Call<'_, E, EditMessageReplyMarkup> {
        self.prepare(EditMessageReplyMarkup { chat_id, message_id, reply_markup })
    }

    pub fn answer_callback_query(&self, callback_query_id: impl Into<String>) -> Call<'_, E, AnswerCallbackQuery> {
        self.prepare(AnswerCallbackQuery {
            callback_query_id: callback_query_id.into(),
            text: None,
            show_alert: None,
        })
    }

    pub fn answer_inline_query(
        &self,
        inline_query_id: impl Into<String>,
        results: Vec<InlineQueryResult>,
    ) -> Call<'_, E, AnswerInlineQuery> {
        self.prepare(AnswerInlineQuery {
            inline_query_id: inline_query_id.into(),
            results,
            cache_time: None,
            is_personal: None,
            next_offset: None,
            button: None,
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

    pub fn create_new_sticker_set(
        &self,
        user_id: UserId,
        name: impl Into<String>,
        title: impl Into<String>,
        sticker: InputSticker,
    ) -> Call<'_, E, CreateNewStickerSet> {
        self.prepare(CreateNewStickerSet {
            user_id,
            name: name.into(),
            title: title.into(),
            stickers: vec![sticker],
        })
    }

    pub fn add_sticker_to_set(
        &self,
        user_id: UserId,
        name: impl Into<String>,
        sticker: InputSticker,
    ) -> Call<'_, E, AddStickerToSet> {
        self.prepare(AddStickerToSet { user_id, name: name.into(), sticker })
    }

    pub const fn delete_sticker_from_set(&self, sticker: TelegramFileId) -> Call<'_, E, DeleteStickerFromSet> {
        self.prepare(DeleteStickerFromSet { sticker })
    }

    pub const fn set_my_commands(&self, commands: Vec<BotCommand>) -> Call<'_, E, SetMyCommands> {
        self.prepare(SetMyCommands { commands, scope: None })
    }

    pub const fn set_chat_menu_button(&self, menu_button: MenuButton) -> Call<'_, E, SetChatMenuButton> {
        self.prepare(SetChatMenuButton { menu_button })
    }

    const fn prepare<M: Method>(&self, method: M) -> Call<'_, E, M> {
        Call { client: self, method }
    }
}

#[derive(Default)]
struct Limiter {
    overall: DateTime<Utc>,
    chats: HashMap<ChatId, DateTime<Utc>>,
}

impl Limiter {
    fn reserve(&mut self, chat: ChatId, now: DateTime<Utc>) -> DateTime<Utc> {
        self.chats.retain(|_, next| *next > now);
        let overall = now.max(self.overall);
        self.overall = overall + TimeDelta::milliseconds(1000 / 30);
        let at = overall.max(self.chats.get(&chat).copied().unwrap_or(now));
        let per_chat = if chat.0 < 0 {
            TimeDelta::seconds(3)
        } else {
            TimeDelta::seconds(1)
        };
        self.chats.insert(chat, at + per_chat);
        at
    }
}

pub struct Call<'a, E: Env, M> {
    client: &'a Client<E>,
    method: M,
}

impl<'a, E: Env, M: Method + 'a> IntoFuture for Call<'a, E, M> {
    type Output = Result<M::Response, TelegramError>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { self.client.call(&self.method).await })
    }
}

#[derive(Debug, Default, Serialize)]
pub struct SendOptions {
    #[serde(skip_serializing_if = "ReplyParameters::is_unset")]
    pub reply_parameters: ReplyParameters,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_notification: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<ReplyMarkup>,
}

#[derive(Debug, Default, Serialize)]
pub struct ReplyParameters {
    message_id: Option<MessageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_sending_without_reply: Option<bool>,
}

impl ReplyParameters {
    const fn is_unset(&self) -> bool {
        self.message_id.is_none()
    }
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
    pub fn reply_to_message_id(mut self, message_id: MessageId) -> Self {
        self.method.options().reply_parameters.message_id = Some(message_id);
        self
    }

    #[must_use]
    pub fn allow_sending_without_reply(mut self, allow: bool) -> Self {
        self.method.options().reply_parameters.allow_sending_without_reply = Some(allow);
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
    pub chat_id: ChatId,
    pub text: String,
    pub parse_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_preview_options: Option<LinkPreviewOptions>,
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

    fn limited_chat(&self) -> Option<ChatId> {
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
pub struct SendMessageDraft {
    pub chat_id: ChatId,
    pub draft_id: i64,
    pub text: String,
    pub parse_mode: &'static str,
}

impl Method for SendMessageDraft {
    const NAME: &'static str = "sendMessageDraft";
    const RETRY: bool = false;
    type Response = bool;
}

#[derive(Debug)]
pub struct InputFile {
    pub name: String,
    pub bytes: Bytes,
}

#[derive(Debug, Serialize)]
pub struct SendDocument {
    pub chat_id: ChatId,
    #[serde(skip)]
    pub document: InputFile,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    pub parse_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_content_type_detection: Option<bool>,
}

impl Method for SendDocument {
    const NAME: &'static str = "sendDocument";
    type Response = IgnoredAny;

    fn limited_chat(&self) -> Option<ChatId> {
        Some(self.chat_id)
    }

    fn document(&self) -> Option<&InputFile> {
        Some(&self.document)
    }
}

impl<E: Env> Call<'_, E, SendDocument> {
    #[must_use]
    pub const fn disable_content_type_detection(mut self) -> Self {
        self.method.disable_content_type_detection = Some(true);
        self
    }
}

#[derive(Debug, Serialize)]
pub struct SendSticker {
    pub chat_id: ChatId,
    pub sticker: TelegramFileId,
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

    fn limited_chat(&self) -> Option<ChatId> {
        Some(self.chat_id)
    }
}

#[derive(Debug, Serialize)]
pub struct EditMessageText {
    pub chat_id: ChatId,
    pub message_id: MessageId,
    pub text: String,
    pub parse_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_preview_options: Option<LinkPreviewOptions>,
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
    pub chat_id: ChatId,
    pub message_id: MessageId,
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
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_alert: Option<bool>,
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
pub struct InlineQueryResultsButton {
    text: String,
    start_parameter: String,
}

#[derive(Debug, Serialize)]
pub struct AnswerInlineQuery {
    pub inline_query_id: String,
    pub results: Vec<InlineQueryResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_time: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_personal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub button: Option<InlineQueryResultsButton>,
}

impl Method for AnswerInlineQuery {
    const NAME: &'static str = "answerInlineQuery";
    type Response = IgnoredAny;
}

impl<E: Env> Call<'_, E, AnswerInlineQuery> {
    #[must_use]
    pub const fn cache_time(mut self, seconds: u32) -> Self {
        self.method.cache_time = Some(seconds);
        self
    }

    #[must_use]
    pub const fn is_personal(mut self, is_personal: bool) -> Self {
        self.method.is_personal = Some(is_personal);
        self
    }

    #[must_use]
    pub fn next_offset(mut self, offset: impl Into<String>) -> Self {
        self.method.next_offset = Some(offset.into());
        self
    }

    #[must_use]
    pub fn start_button(mut self, text: impl Into<String>, start_parameter: impl Into<String>) -> Self {
        self.method.button = Some(InlineQueryResultsButton {
            text: text.into(),
            start_parameter: start_parameter.into(),
        });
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
    pub file_id: TelegramFileId,
}

impl Method for GetFile {
    const NAME: &'static str = "getFile";
    type Response = File;
}

/// updates stay raw, so one the bot can't parse doesn't hold up the others
#[derive(Debug, Serialize)]
pub struct GetUpdates {
    offset: i64,
    timeout: u32,
    allowed_updates: &'static [&'static str],
}

impl Method for GetUpdates {
    const NAME: &'static str = "getUpdates";
    type Response = Vec<Box<serde_json::value::RawValue>>;

    fn timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(60))
    }
}

#[derive(Debug, Serialize)]
#[expect(clippy::empty_structs_with_brackets)] // serializes to {}, a unit struct to null
pub struct DeleteWebhook {}

impl Method for DeleteWebhook {
    const NAME: &'static str = "deleteWebhook";
    type Response = bool;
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
    sticker: TelegramFileId,
    format: StickerFormat,
    emoji_list: Vec<String>,
    keywords: Vec<String>,
}

impl InputSticker {
    pub fn new(sticker: TelegramFileId, format: StickerFormat, emoji: impl Into<String>, keywords: &[String]) -> Self {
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
            sticker,
            format,
            emoji_list: vec![emoji.into()],
            keywords,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CreateNewStickerSet {
    pub user_id: UserId,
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
    pub user_id: UserId,
    pub name: String,
    pub sticker: InputSticker,
}

impl Method for AddStickerToSet {
    const NAME: &'static str = "addStickerToSet";
    type Response = IgnoredAny;
}

#[derive(Debug, Serialize)]
pub struct DeleteStickerFromSet {
    pub sticker: TelegramFileId,
}

impl Method for DeleteStickerFromSet {
    const NAME: &'static str = "deleteStickerFromSet";
    type Response = IgnoredAny;
}

#[derive(Debug, Clone, Serialize)]
pub struct BotCommand {
    pub command: String,
    pub description: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BotCommandScope {
    Chat { chat_id: ChatId },
}

#[derive(Debug, Serialize)]
pub struct SetMyCommands {
    pub commands: Vec<BotCommand>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<BotCommandScope>,
}

impl Method for SetMyCommands {
    const NAME: &'static str = "setMyCommands";
    type Response = IgnoredAny;
}

impl<E: Env> Call<'_, E, SetMyCommands> {
    #[must_use]
    pub const fn scope(mut self, scope: BotCommandScope) -> Self {
        self.method.scope = Some(scope);
        self
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MenuButton {
    Commands,
}

#[derive(Debug, Serialize)]
pub struct SetChatMenuButton {
    pub menu_button: MenuButton,
}

impl Method for SetChatMenuButton {
    const NAME: &'static str = "setChatMenuButton";
    type Response = IgnoredAny;
}

#[cfg(test)]
mod tests;
