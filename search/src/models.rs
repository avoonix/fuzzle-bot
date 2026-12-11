pub struct EmbeddingModel {
    pub id: &'static str,
    pub dimensions: usize,
    pub image_size: u32,
    pub thresholds: Thresholds,
}

pub struct Thresholds {
    pub duplicate_candidate: f32,
}

pub const SIGLIP2_SO400M: EmbeddingModel = EmbeddingModel {
    id: "siglip2-so400m-q8",
    dimensions: 1152,
    image_size: 256,
    thresholds: Thresholds { duplicate_candidate: 0.93 },
};

pub const SIMILARITY: EmbeddingModel = SIGLIP2_SO400M;
pub const DUPLICATES: EmbeddingModel = SIGLIP2_SO400M;
pub const ACTIVE: &[EmbeddingModel] = &[SIGLIP2_SO400M];

pub fn edge_models() -> impl Iterator<Item = &'static EmbeddingModel> {
    ACTIVE.iter()
}

#[must_use]
pub fn by_id(id: &str) -> Option<&'static EmbeddingModel> {
    ACTIVE.iter().find(|model| model.id == id)
}
