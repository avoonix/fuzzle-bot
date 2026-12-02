#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    Server,
    Edge,
}

pub struct EmbeddingModel {
    pub id: &'static str,
    pub dimensions: usize,
    pub store: Store,
    pub thresholds: Thresholds,
}

pub struct Thresholds {
    pub auto_ban: f32,
    pub duplicate_candidate: f32,
    pub broad_suggestion: f32,
    pub close_suggestion: f32,
}

pub const CLIP_L: EmbeddingModel = EmbeddingModel {
    id: "clip-l-q8",
    dimensions: 768,
    store: Store::Server,
    thresholds: Thresholds {
        auto_ban: 0.6,
        duplicate_candidate: 0.96,
        broad_suggestion: 0.7,
        close_suggestion: 0.9,
    },
};

pub const SIGLIP2_SO400M: EmbeddingModel = EmbeddingModel {
    id: "siglip2-so400m-q8",
    dimensions: 1152,
    store: Store::Edge,
    thresholds: Thresholds {
        auto_ban: 0.69,
        duplicate_candidate: 0.93,
        broad_suggestion: 0.73,
        close_suggestion: 0.91,
    },
};

pub const COLOR_HISTOGRAM: EmbeddingModel = EmbeddingModel {
    id: "color-histogram",
    dimensions: 125,
    store: Store::Edge,
    thresholds: Thresholds {
        auto_ban: 1.0,
        duplicate_candidate: 1.0,
        broad_suggestion: 1.0,
        close_suggestion: 1.0,
    },
};

pub const SIMILARITY_SEARCH: EmbeddingModel = CLIP_L;
pub const SIMILARITY_PREVIEW: EmbeddingModel = SIGLIP2_SO400M;
pub const FREE_TEXT_SEARCH: EmbeddingModel = CLIP_L;
pub const BANS: EmbeddingModel = CLIP_L;
pub const DUPLICATES: EmbeddingModel = CLIP_L;
pub const TAG_SUGGESTIONS: EmbeddingModel = CLIP_L;
pub const ACTIVE: &[EmbeddingModel] = &[CLIP_L, SIGLIP2_SO400M];
pub const QDRANT_SERVER: EmbeddingModel = CLIP_L;
pub const HISTOGRAM_WITH: EmbeddingModel = SIGLIP2_SO400M;

pub fn edge_models() -> impl Iterator<Item = &'static EmbeddingModel> {
    ACTIVE.iter().filter(|model| model.store == Store::Edge)
}

#[must_use]
pub fn by_id(id: &str) -> Option<&'static EmbeddingModel> {
    ACTIVE.iter().find(|model| model.id == id)
}
