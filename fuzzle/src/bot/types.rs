use env::Env;
use telegram::{Call, ChatId, EditMessageText, InputFile, MessageId, SendDocument, SendMessage, SendMessageDraft};

use crate::text::Markdown;

pub type Telegram<E> = telegram::Client<E>;

pub trait TelegramExt<E: Env> {
    fn send_markdown(&self, chat: ChatId, text: impl Into<Markdown>) -> Call<'_, E, SendMessage>;

    fn edit_message_markdown(
        &self,
        chat: ChatId,
        message_id: MessageId,
        text: impl Into<Markdown>,
    ) -> Call<'_, E, EditMessageText>;

    fn send_document_markdown(
        &self,
        chat: ChatId,
        document: InputFile,
        caption: Option<Markdown>,
    ) -> Call<'_, E, SendDocument>;

    fn send_draft_markdown(
        &self,
        chat: ChatId,
        draft_id: i64,
        text: impl Into<Markdown>,
    ) -> Call<'_, E, SendMessageDraft>;
}

impl<E: Env> TelegramExt<E> for Telegram<E> {
    fn send_markdown(&self, chat: ChatId, text: impl Into<Markdown>) -> Call<'_, E, SendMessage> {
        #[expect(clippy::disallowed_methods)]
        self.send_message(chat, text.into())
    }

    fn edit_message_markdown(
        &self,
        chat: ChatId,
        message_id: MessageId,
        text: impl Into<Markdown>,
    ) -> Call<'_, E, EditMessageText> {
        #[expect(clippy::disallowed_methods)]
        self.edit_message_text(chat, message_id, text.into())
    }

    fn send_document_markdown(
        &self,
        chat: ChatId,
        document: InputFile,
        caption: Option<Markdown>,
    ) -> Call<'_, E, SendDocument> {
        #[expect(clippy::disallowed_methods)]
        self.send_document(chat, document, caption.map(Into::into))
    }

    fn send_draft_markdown(
        &self,
        chat: ChatId,
        draft_id: i64,
        text: impl Into<Markdown>,
    ) -> Call<'_, E, SendMessageDraft> {
        #[expect(clippy::disallowed_methods)]
        self.send_message_draft(chat, draft_id, text.into())
    }
}
