use anyhow::Result;
use base64::{Engine, engine::general_purpose};
use blake2::{Blake2b, Digest, digest::consts::U16};

use crate::util::StickerFileId;

type Blake2b128 = Blake2b<U16>;
pub fn calculate_sticker_file_hash(buf: Vec<u8>) -> Result<StickerFileId> {
    let hash = Blake2b128::digest(buf);
    Ok(general_purpose::URL_SAFE_NO_PAD.encode(hash).into())
}
