use telegram::UserId;

use crate::bot::InternalError;

#[derive(Debug)]
pub struct DecodedStickerId {
    pub owner_id: UserId,
    pub set_id: i64,
}

#[must_use]
// https://github.com/LyoSU/fStikBot/blob/fca2d4b4c3433332f0f4d7a994b0f2d84d69bc0f/update-packs.js#L15
pub fn decode_sticker_set_id(set_id: i64) -> Result<DecodedStickerId, anyhow::Error> {
    let upper ;
    let lower ;

    if ((set_id >> 24 & 0xff) == 0xff) { // for 64-bit ids
        upper = (set_id >> 32) + 0x100000000;
        lower = (set_id & 0xf);
    } else {
        upper = set_id >> 32;
        lower = set_id & 0xffffffff;
    }

    Ok(
        DecodedStickerId {
            owner_id: UserId::try_from(upper)?,
            set_id: lower,
        }
    )
}
