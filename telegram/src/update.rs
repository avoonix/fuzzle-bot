use serde::{Deserialize, Serialize};

use crate::{ChatId, MessageId, PhotoSize, Sticker, UserId};

#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(flatten)]
    pub kind: UpdateKind,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateKind {
    Message(Message),
    CallbackQuery(CallbackQuery),
    InlineQuery(InlineQuery),
    ChosenInlineResult(ChosenInlineResult),
}

impl Update {
    pub const fn from(&self) -> Option<&User> {
        match &self.kind {
            UpdateKind::Message(message) => message.from.as_ref(),
            UpdateKind::CallbackQuery(query) => Some(&query.from),
            UpdateKind::InlineQuery(query) => Some(&query.from),
            UpdateKind::ChosenInlineResult(result) => Some(&result.from),
        }
    }

    pub fn sender(&self) -> Option<UserId> {
        self.from().map(|user| user.id).or_else(|| self.chat()?.id.as_user())
    }

    pub fn chat(&self) -> Option<&Chat> {
        match &self.kind {
            UpdateKind::Message(message) => Some(&message.chat),
            UpdateKind::CallbackQuery(query) => query.message.as_ref().map(|message| &message.chat),
            UpdateKind::InlineQuery(_) | UpdateKind::ChosenInlineResult(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: UserId,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat {
    pub id: ChatId,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Message {
    pub message_id: MessageId,
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub sender_chat: Option<Chat>,
    #[serde(default)]
    pub via_bot: Option<User>,
    #[serde(default)]
    pub new_chat_members: Vec<User>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub entities: Vec<MessageEntity>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub caption_entities: Vec<MessageEntity>,
    #[serde(default)]
    pub sticker: Option<Sticker>,
    #[serde(default)]
    pub photo: Vec<PhotoSize>,
    #[serde(default)]
    pub users_shared: Option<UsersShared>,
    #[serde(default)]
    pub chat_shared: Option<ChatShared>,
    #[serde(default)]
    pub forward_origin: Option<MessageOrigin>,
    #[serde(default)]
    pub external_reply: Option<ExternalReplyInfo>,
    #[serde(default)]
    pub reply_to_message: Option<Box<Self>>,
}

impl Message {
    /// entities of the text and the caption with the text they cover
    pub fn entities(&self) -> impl Iterator<Item = (&MessageEntity, &str)> {
        let text = self
            .text
            .iter()
            .flat_map(|text| self.entities.iter().map(move |entity| (entity, text)));
        let caption = self
            .caption
            .iter()
            .flat_map(|text| self.caption_entities.iter().map(move |entity| (entity, text)));
        text.chain(caption)
            .filter_map(|(entity, text)| Some((entity, entity.text(text)?)))
    }

    /// users the message names: sender, bot, new members, text mentions, forward and reply origins, and the same for the replied-to message
    pub fn mentioned_users(&self) -> Vec<&User> {
        let mut users: Vec<&User> = self
            .from
            .iter()
            .chain(&self.via_bot)
            .chain(&self.new_chat_members)
            .collect();
        users.extend(
            self.entities
                .iter()
                .chain(&self.caption_entities)
                .filter_map(|entity| entity.user.as_ref()),
        );
        users.extend(self.origins().filter_map(|origin| match origin {
            MessageOrigin::User { sender_user } => Some(sender_user),
            _ => None,
        }));
        users.extend(self.reply_to_message.iter().flat_map(|reply| reply.mentioned_users()));
        users
    }

    /// chats the message names: the sender chat, forward and reply origins, and the same for the replied-to message
    pub fn mentioned_chats(&self) -> Vec<&Chat> {
        let mut chats: Vec<&Chat> = self.sender_chat.iter().collect();
        chats.extend(self.origins().filter_map(|origin| match origin {
            MessageOrigin::Chat { sender_chat: chat } | MessageOrigin::Channel { chat } => Some(chat),
            _ => None,
        }));
        chats.extend(self.reply_to_message.iter().flat_map(|reply| reply.mentioned_chats()));
        chats
    }

    fn origins(&self) -> impl Iterator<Item = &MessageOrigin> {
        self.forward_origin
            .iter()
            .chain(self.external_reply.iter().map(|reply| &reply.origin))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MessageEntity {
    #[serde(rename = "type")]
    pub kind: String,
    pub offset: usize,
    pub length: usize,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
}

impl MessageEntity {
    fn text<'a>(&self, text: &'a str) -> Option<&'a str> {
        text.get(utf16_index(text, self.offset)?..utf16_index(text, self.offset + self.length)?)
    }
}

/// Telegram counts entity offsets in UTF-16 code units
fn utf16_index(text: &str, units: usize) -> Option<usize> {
    let mut counted = 0;
    for (index, c) in text.char_indices() {
        if counted == units {
            return Some(index);
        }
        counted += c.len_utf16();
    }
    (counted == units).then_some(text.len())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageOrigin {
    User {
        sender_user: User,
    },
    Chat {
        sender_chat: Chat,
    },
    Channel {
        chat: Chat,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ExternalReplyInfo {
    pub origin: MessageOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UsersShared {
    pub users: Vec<SharedUser>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SharedUser {
    pub user_id: UserId,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ChatShared {
    pub chat_id: ChatId,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    pub from: User,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub inline_message_id: Option<String>,
    #[serde(default)]
    pub data: Option<String>,
}

impl CallbackQuery {
    pub fn chat_id(&self) -> Option<ChatId> {
        self.message.as_ref().map(|message| message.chat.id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InlineQuery {
    pub id: String,
    pub from: User,
    pub query: String,
    pub offset: String,
    #[serde(default)]
    pub chat_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ChosenInlineResult {
    pub result_id: String,
    pub from: User,
    pub query: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_offsets_count_utf16_units() {
        let message: Message = serde_json::from_value(serde_json::json!({
            "message_id": 1, "chat": {"id": 5},
            "text": "🦊 é t.me/addstickers/fox",
            "entities": [{"type": "url", "offset": 5, "length": 20}],
        }))
        .expect("valid message");
        let texts: Vec<&str> = message.entities().map(|(_, text)| text).collect();
        assert_eq!(texts, ["t.me/addstickers/fox"]);
    }
}
