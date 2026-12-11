use serde::{Deserialize, Serialize};

use crate::TelegramFileId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineKeyboardMarkup {
    pub inline_keyboard: Vec<Vec<InlineKeyboardButton>>,
}

impl InlineKeyboardMarkup {
    pub fn new<R: IntoIterator<Item = InlineKeyboardButton>>(rows: impl IntoIterator<Item = R>) -> Self {
        Self {
            inline_keyboard: rows.into_iter().map(|row| row.into_iter().collect()).collect(),
        }
    }

    #[must_use]
    pub fn append_row(mut self, row: impl IntoIterator<Item = InlineKeyboardButton>) -> Self {
        self.inline_keyboard.push(row.into_iter().collect());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineKeyboardButton {
    pub text: String,
    #[serde(flatten)]
    pub kind: InlineKeyboardButtonKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<ButtonStyle>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InlineKeyboardButtonKind {
    CallbackData(String),
    Url(String),
    LoginUrl(LoginUrl),
    SwitchInlineQuery(String),
    SwitchInlineQueryCurrentChat(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    Primary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginUrl {
    pub url: String,
}

impl InlineKeyboardButton {
    fn new(text: impl Into<String>, kind: InlineKeyboardButtonKind) -> Self {
        Self { text: text.into(), kind, style: None }
    }

    pub fn callback(text: impl Into<String>, data: impl Into<String>) -> Self {
        Self::new(text, InlineKeyboardButtonKind::CallbackData(data.into()))
    }

    pub fn url(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self::new(text, InlineKeyboardButtonKind::Url(url.into()))
    }

    pub fn login(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self::new(text, InlineKeyboardButtonKind::LoginUrl(LoginUrl { url: url.into() }))
    }

    pub fn switch_inline_query(text: impl Into<String>, query: impl Into<String>) -> Self {
        Self::new(text, InlineKeyboardButtonKind::SwitchInlineQuery(query.into()))
    }

    pub fn switch_inline_query_current_chat(text: impl Into<String>, query: impl Into<String>) -> Self {
        Self::new(text, InlineKeyboardButtonKind::SwitchInlineQueryCurrentChat(query.into()))
    }

    #[must_use]
    pub fn primary(self, primary: bool) -> Self {
        Self {
            style: primary.then_some(ButtonStyle::Primary),
            ..self
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReplyMarkup {
    InlineKeyboard(InlineKeyboardMarkup),
    Keyboard(KeyboardMarkup),
    KeyboardRemove { remove_keyboard: bool },
}

impl ReplyMarkup {
    pub const fn kb_remove() -> Self {
        Self::KeyboardRemove { remove_keyboard: true }
    }
}

impl From<InlineKeyboardMarkup> for ReplyMarkup {
    fn from(markup: InlineKeyboardMarkup) -> Self {
        Self::InlineKeyboard(markup)
    }
}

impl From<KeyboardMarkup> for ReplyMarkup {
    fn from(markup: KeyboardMarkup) -> Self {
        Self::Keyboard(markup)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardMarkup {
    pub keyboard: Vec<Vec<KeyboardButton>>,
    pub is_persistent: bool,
    pub resize_keyboard: bool,
    pub input_field_placeholder: String,
}

impl KeyboardMarkup {
    pub fn new(keyboard: Vec<Vec<KeyboardButton>>, input_field_placeholder: impl Into<String>) -> Self {
        Self {
            keyboard,
            is_persistent: true,
            resize_keyboard: true,
            input_field_placeholder: input_field_placeholder.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardButton {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_chat: Option<KeyboardButtonRequestChat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_users: Option<KeyboardButtonRequestUsers>,
}

impl KeyboardButton {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            request_chat: None,
            request_users: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardButtonRequestChat {
    pub request_id: i32,
    pub chat_is_channel: bool,
    pub chat_has_username: bool,
    pub request_username: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardButtonRequestUsers {
    pub request_id: i32,
    pub user_is_bot: bool,
    pub request_username: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InlineQueryResult {
    Article(InlineQueryResultArticle),
    Sticker {
        id: String,
        sticker_file_id: TelegramFileId,
    },
}

impl InlineQueryResult {
    pub fn sticker(id: impl Into<String>, sticker_file_id: TelegramFileId) -> Self {
        Self::Sticker { id: id.into(), sticker_file_id }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InputTextMessageContent {
    message_text: String,
    parse_mode: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct InlineQueryResultArticle {
    id: String,
    title: String,
    input_message_content: InputTextMessageContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumbnail_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumbnail_width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumbnail_height: Option<u32>,
}

impl InlineQueryResultArticle {
    pub fn new(id: impl Into<String>, title: impl Into<String>, markdown: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            input_message_content: InputTextMessageContent {
                message_text: markdown.into(),
                parse_mode: "MarkdownV2",
            },
            description: None,
            thumbnail_url: None,
            thumbnail_width: None,
            thumbnail_height: None,
        }
    }

    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    #[must_use]
    pub fn thumbnail(mut self, url: impl Into<String>, size: u32) -> Self {
        self.thumbnail_url = Some(url.into());
        self.thumbnail_width = Some(size);
        self.thumbnail_height = Some(size);
        self
    }
}

impl From<InlineQueryResultArticle> for InlineQueryResult {
    fn from(article: InlineQueryResultArticle) -> Self {
        Self::Article(article)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickerSet {
    pub name: String,
    pub title: String,
    pub sticker_type: String,
    pub stickers: Vec<Sticker>,
}

impl StickerSet {
    pub fn is_regular(&self) -> bool {
        self.sticker_type == "regular"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sticker {
    pub file_id: TelegramFileId,
    pub file_unique_id: String,
    #[serde(rename = "type")]
    pub sticker_type: String,
    pub is_animated: bool,
    pub is_video: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<PhotoSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_name: Option<String>,
}

impl Sticker {
    pub const fn is_raster(&self) -> bool {
        !self.is_animated && !self.is_video
    }

    pub fn is_regular(&self) -> bool {
        self.sticker_type == "regular"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoSize {
    pub file_id: TelegramFileId,
    pub file_unique_id: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub file_id: TelegramFileId,
    #[serde(default)]
    pub file_size: Option<u64>,
    #[serde(default)]
    pub file_path: Option<String>,
}
