use telegram::UserId;

// https://github.com/LyoSU/fStikBot/blob/fca2d4b4c3433332f0f4d7a994b0f2d84d69bc0f/update-packs.js#L15
pub fn decode_sticker_set_owner(set_id: i64) -> Result<UserId, anyhow::Error> {
    let owner = if (set_id >> 24 & 0xff) == 0xff {
        // for 64-bit ids
        (set_id >> 32) + 0x100000000
    } else {
        set_id >> 32
    };
    Ok(UserId::try_from(owner)?)
}
