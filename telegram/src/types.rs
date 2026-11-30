use serde::{Deserialize, Serialize};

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
        Self {
            text: text.into(),
            kind,
            style: None,
        }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub message_id: i32,
    pub chat: Chat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat {
    pub id: i64,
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
    pub file_id: String,
    pub file_unique_id: String,
    pub is_animated: bool,
    pub is_video: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<PhotoSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
}

impl Sticker {
    pub const fn is_raster(&self) -> bool {
        !self.is_animated && !self.is_video
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoSize {
    pub file_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub file_id: String,
    #[serde(default)]
    pub file_size: Option<u64>,
    #[serde(default)]
    pub file_path: Option<String>,
}
