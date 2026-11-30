use env::Env;
use telegram::{Call, EditMessageText, SendMessage};
use teloxide::{
    adaptors::{DefaultParseModeRequest, throttle::ThrottlingRequest, DefaultParseMode, Throttle},
    payloads::{SendDocument, SendDocumentSetters},
    requests::{MultipartRequest, Requester},
    types::{ChatId, MessageId, Recipient},
};

use crate::text::Markdown;

// pub type Bot = DefaultParseMode<Throttle<teloxide::Bot>>;
pub type Bot = Throttle<DefaultParseMode<teloxide::Bot>>;

pub type Telegram<E> = telegram::Client<E>;

pub trait TelegramExt<E: Env> {
    fn send_markdown(&self, chat: impl Into<ChatId>, text: impl Into<Markdown>) -> Call<'_, E, SendMessage>;

    fn edit_message_markdown(
        &self,
        chat: impl Into<ChatId>,
        message_id: MessageId,
        text: impl Into<Markdown>,
    ) -> Call<'_, E, EditMessageText>;
}

impl<E: Env> TelegramExt<E> for Telegram<E> {
    fn send_markdown(&self, chat: impl Into<ChatId>, text: impl Into<Markdown>) -> Call<'_, E, SendMessage> {
        #[allow(clippy::disallowed_methods)]
        self.send_message(chat.into().0, text.into())
    }

    fn edit_message_markdown(
        &self,
        chat: impl Into<ChatId>,
        message_id: MessageId,
        text: impl Into<Markdown>,
    ) -> Call<'_, E, EditMessageText> {
        #[allow(clippy::disallowed_methods)]
        self.edit_message_text(chat.into().0, message_id.0, text.into())
    }
}

pub trait SendDocumentExt {
    fn markdown_caption<T>(self, value: T) -> Self
    where
        T: Into<Markdown>;
}

impl SendDocumentExt for ThrottlingRequest<DefaultParseModeRequest<MultipartRequest<SendDocument>>> {
    fn markdown_caption<T>(self, value: T) -> Self
    where
        T: Into<Markdown>,
    {
        #[allow(clippy::disallowed_methods)]
        self.caption(value.into())
    }
}
