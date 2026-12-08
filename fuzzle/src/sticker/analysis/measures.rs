use serde::{Deserialize, Serialize};

use crate::util::StickerId;

#[derive(PartialEq, Serialize, Deserialize, Debug, Clone)]
pub struct Match {
    pub distance: f32,
    pub sticker_id: StickerId,
}

impl Eq for Match {}

impl PartialOrd for Match {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Match {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.distance
            .total_cmp(&other.distance)
            .then(self.sticker_id.cmp(&other.sticker_id))
    }
}
