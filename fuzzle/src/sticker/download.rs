use base64::{engine::general_purpose, Engine};
use once_cell::sync::Lazy;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};
use tokio::{
    fs::{create_dir_all, try_exists, File},
    io::{AsyncReadExt, AsyncWriteExt},
};

use telegram::TelegramFileId;

use crate::{bot::{BotError, InternalError, Telegram}, util::StickerFileId};

#[derive(Debug, Clone, Copy)]
pub enum FileKind {
    Image,
    Tgs,
    Unknown,
    // TODO: parse other file types (video, tgs)
}

impl From<&str> for FileKind {
    fn from(file: &str) -> Self {
        if file.ends_with(".webp")
            || file.ends_with(".jpeg")
            || file.ends_with(".jpg")
            || file.ends_with(".png")
        {
            // some sticker packs apparently have png stickers desipite .webp file extension???
            Self::Image
        } else if file.ends_with(".tgs") {
            Self::Tgs
        } else {
            Self::Unknown
            // Err(anyhow::anyhow!("unknown file type"))
        }
    }
}

#[tracing::instrument(skip(telegram))]
pub async fn fetch_sticker_file<E: env::Env>(
    telegram_file_identifier: TelegramFileId,
    telegram: &Telegram<E>,
) -> Result<(Vec<u8>, telegram::File), InternalError> {
    let file = telegram.get_file(telegram_file_identifier).await?;
    let path = file.file_path.as_deref().ok_or_else(|| anyhow::anyhow!("file {} has no path", file.file_id.0))?;
    let buf = telegram.download(path).await?.to_vec();
    match file.file_size {
        Some(size) if buf.len() as u64 != size => Err(anyhow::anyhow!("file size mismatch: {} != {size}", buf.len()))?,
        _ => Ok((buf, file)),
    }
}
