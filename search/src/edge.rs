use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use qdrant_edge::{
    AnyVariants, Condition, CountRequest, CreateIndex, CreateVectorName, DeleteVectorName, Direction, Distance,
    EdgeConfigBuilder, EdgeOptimizersConfig, EdgeShard, EdgeVectorParams, EdgeVectorParamsBuilder, FieldCondition,
    FieldIndexOperations, Filter, HasIdCondition, HasVectorCondition, HnswIndexConfig, IntegerIndexParamsBuilder,
    IsEmptyCondition, JsonPath, KeywordIndexParamsBuilder, Match, Memory, NamedQuery, OperationError, OrderBy, Payload,
    PayloadFieldSchema, PayloadOps, PayloadSchemaParams, PayloadSelector, PayloadSelectorInclude, PointId,
    PointInsertOperations, PointOperations, PointStructPersisted, PointVectorsPersisted, QuantizationConfig, QueryEnum,
    QueryRequest, Range, RecommendQuery, RetrieveRequest, ScoredPoint, ScoringQuery, ScrollRequest, SetPayloadOp,
    StartFrom, UpdateOperation, UpdateVectorsOp, ValueVariants, VectorInternal, VectorNameConfig, VectorNameOperations,
    VectorOperations, VectorPersisted, VectorStructInternal, VectorStructPersisted, WithPayloadInterface, WithVector,
    external::ordered_float::OrderedFloat,
};
use serde_json::{Value, json};

use crate::models::{self, EmbeddingModel, SIMILARITY};

const MAX_UNINDEXED_FOR_SIMILAR: usize = 100_000;

#[derive(Debug, Clone, thiserror::Error)]
#[error("qdrant edge: {0}")]
pub struct EdgeError(String);

impl From<OperationError> for EdgeError {
    fn from(error: OperationError) -> Self {
        Self(error.to_string())
    }
}

impl From<std::num::TryFromIntError> for EdgeError {
    fn from(error: std::num::TryFromIntError) -> Self {
        Self(error.to_string())
    }
}

impl From<std::io::Error> for EdgeError {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collection {
    Stickers,
    Tags,
    Banned,
}

impl Collection {
    pub const ALL: [Self; 3] = [Self::Stickers, Self::Tags, Self::Banned];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stickers => "stickers",
            Self::Tags => "tags",
            Self::Banned => "banned",
        }
    }

    const fn point_kind(self) -> &'static str {
        match self {
            Self::Stickers | Self::Banned => "sticker-file",
            Self::Tags => "tag",
        }
    }

    const fn name_field(self) -> &'static str {
        match self {
            Self::Stickers | Self::Banned => "file_id",
            Self::Tags => "name",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickerPayload {
    pub file_id: String,
    pub tags: Vec<String>,
    pub emojis: Vec<String>,
    pub created_at: i64,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Newest,
    Random { seed: i64 },
}

#[derive(Debug, Clone)]
pub enum Like {
    Text(Vec<f32>),
    Stickers {
        positive: Vec<String>,
        negative: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct StickerQuery {
    pub tags: Vec<Vec<String>>,
    pub blacklist: Vec<String>,
    pub emojis: Vec<String>,
    pub order: Order,
    pub like: Option<Like>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone, Default)]
pub struct CollectionCounts {
    pub points: usize,
    pub with_vector: Vec<(&'static str, usize)>,
    pub without_vector: usize,
}

pub struct Edge {
    stickers: EdgeShard,
    tags: EdgeShard,
    banned: EdgeShard,
    created: bool,
    writes: Mutex<()>,
    similar_ready: AtomicBool,
}

const NEWEST_FIELD: &str = "newest";
const R_FIELD: &str = "r";
const R_RANGE: u64 = 1 << 53;
const SCROLL_PAGE: usize = 10_000;

impl Edge {
    #[tracing::instrument(err(Debug))]
    pub fn open(dir: &Path) -> Result<Self, EdgeError> {
        let created = !dir.join(Collection::Stickers.name()).exists();
        let keyword = || PayloadSchemaParams::Keyword(KeywordIndexParamsBuilder::new().build());
        let ordered =
            || PayloadSchemaParams::Integer(IntegerIndexParamsBuilder::new().lookup(false).range(true).build());
        let boolean = || {
            serde_json::from_value::<PayloadSchemaParams>(json!({ "type": "bool" }))
                .unwrap_or_else(|_| unreachable!("a valid bool index"))
        };
        let edge = Self {
            stickers: open_shard(
                &dir.join(Collection::Stickers.name()),
                true,
                vec![
                    ("tags", keyword()),
                    ("emojis", keyword()),
                    (NEWEST_FIELD, ordered()),
                    (R_FIELD, ordered()),
                    ("hidden", boolean()),
                ],
            )?,
            tags: open_shard(&dir.join(Collection::Tags.name()), false, vec![])?,
            banned: open_shard(&dir.join(Collection::Banned.name()), true, vec![])?,
            created,
            writes: Mutex::new(()),
            similar_ready: AtomicBool::new(false),
        };
        edge.refresh_similar_ready()?;
        Ok(edge)
    }

    #[must_use]
    pub const fn created(&self) -> bool {
        self.created
    }

    const fn shard(&self, collection: Collection) -> &EdgeShard {
        match collection {
            Collection::Stickers => &self.stickers,
            Collection::Tags => &self.tags,
            Collection::Banned => &self.banned,
        }
    }

    #[tracing::instrument(skip_all, fields(file_id = %sticker.file_id), err(Debug))]
    pub fn write_sticker(&self, sticker: &StickerPayload) -> Result<(), EdgeError> {
        let id = point_id(Collection::Stickers, &sticker.file_id);
        let payload = json!({
            "file_id": sticker.file_id,
            "tags": sticker.tags,
            "emojis": sticker.emojis,
            "hidden": sticker.hidden,
            NEWEST_FIELD: newest_order(id, sticker.created_at),
            R_FIELD: random_order(id),
        });
        let _writes = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let stored = self.stickers.retrieve(RetrieveRequest {
            point_ids: vec![id],
            with_payload: Some(WithPayloadInterface::Bool(true)),
            with_vector: Some(WithVector::Bool(false)),
        })?;
        if let Some(record) = stored.into_iter().next() {
            if record.payload.is_some_and(|stored| Value::Object(stored.0) == payload) {
                return Ok(());
            }
            self.stickers
                .update(UpdateOperation::PayloadOperation(PayloadOps::OverwritePayload(SetPayloadOp {
                    payload: to_payload(payload),
                    points: Some(vec![id]),
                    filter: None,
                    key: None,
                })))?;
            return Ok(());
        }
        upsert(&self.stickers, id, HashMap::new(), payload)
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub fn delete(&self, collection: Collection, name: &str) -> Result<(), EdgeError> {
        let _writes = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.shard(collection)
            .update(UpdateOperation::PointOperation(PointOperations::DeletePoints {
                ids: vec![point_id(collection, name)],
            }))?;
        Ok(())
    }

    #[tracing::instrument(skip(self, vectors), err(Debug))]
    pub fn write_vectors(
        &self,
        collection: Collection,
        name: &str,
        vectors: Vec<(&'static str, Vec<f32>)>,
    ) -> Result<(), EdgeError> {
        let id = point_id(collection, name);
        let vectors: HashMap<String, VectorPersisted> = vectors
            .into_iter()
            .map(|(model, vector)| (model.to_owned(), VectorPersisted::Dense(vector)))
            .collect();
        let _writes = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let shard = self.shard(collection);
        if collection != Collection::Stickers && !self.exists(collection, id)? {
            return upsert(shard, id, vectors, json!({ collection.name_field(): name }));
        }
        shard.update(UpdateOperation::VectorOperation(VectorOperations::UpdateVectors(UpdateVectorsOp {
            points: vec![PointVectorsPersisted {
                id,
                vector: VectorStructPersisted::Named(vectors),
            }],
            update_filter: None,
        })))?;
        Ok(())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub fn exists_by_name(&self, collection: Collection, name: &str) -> Result<bool, EdgeError> {
        self.exists(collection, point_id(collection, name))
    }

    #[tracing::instrument(skip(self, model), fields(model = model.id), err(Debug))]
    pub fn has_vector(&self, collection: Collection, name: &str, model: &EmbeddingModel) -> Result<bool, EdgeError> {
        let filter = Filter {
            must: Some(vec![has_id(point_id(collection, name)), has_vector(model.id)]),
            ..Filter::new()
        };
        Ok(self
            .shard(collection)
            .count(CountRequest { filter: Some(filter), exact: true })?
            == 1)
    }

    #[tracing::instrument(skip(self, model), fields(model = model.map(|m| m.id)), err(Debug))]
    pub fn names(&self, collection: Collection, model: Option<&EmbeddingModel>) -> Result<HashSet<String>, EdgeError> {
        let field = collection.name_field();
        let filter = model.map(|model| Filter::new_must(has_vector(model.id)));
        let mut names = HashSet::new();
        let mut offset = None;
        loop {
            let (records, next) = self.shard(collection).scroll(ScrollRequest {
                offset,
                limit: Some(SCROLL_PAGE),
                filter: filter.clone(),
                with_payload: Some(include(field)),
                with_vector: WithVector::Bool(false),
                order_by: None,
            })?;
            names.extend(records.into_iter().filter_map(|record| {
                record
                    .payload
                    .and_then(|payload| payload.0.get(field).and_then(Value::as_str).map(str::to_owned))
            }));
            match next {
                Some(next) => offset = Some(next),
                None => return Ok(names),
            }
        }
    }

    #[tracing::instrument(skip(self, model, names), fields(model = model.id, names = names.len()), err(Debug))]
    pub fn vectors(
        &self,
        collection: Collection,
        model: &EmbeddingModel,
        names: &[String],
    ) -> Result<Vec<(String, Vec<f32>)>, EdgeError> {
        let field = collection.name_field();
        let records = self.shard(collection).retrieve(RetrieveRequest {
            point_ids: names.iter().map(|name| point_id(collection, name)).collect(),
            with_payload: Some(include(field)),
            with_vector: Some(WithVector::Selector(vec![model.id.to_owned()])),
        })?;
        Ok(records
            .into_iter()
            .filter_map(|record| {
                let name = record.payload?.0.get(field)?.as_str()?.to_owned();
                let VectorStructInternal::Named(mut vectors) = record.vector? else {
                    return None;
                };
                match vectors.remove(model.id)? {
                    VectorInternal::Dense(vector) => Some((name, vector)),
                    _ => None,
                }
            })
            .collect())
    }

    /// the names nearest to the vector with their similarity, best first
    #[tracing::instrument(skip(self, model, vector), fields(model = model.id), err(Debug))]
    pub fn nearest_to(
        &self,
        collection: Collection,
        model: &EmbeddingModel,
        vector: Vec<f32>,
        limit: usize,
    ) -> Result<Vec<(String, f32)>, EdgeError> {
        let field = collection.name_field();
        let points = self.shard(collection).query(QueryRequest {
            query: Some(ScoringQuery::Vector(QueryEnum::Nearest(NamedQuery {
                query: VectorInternal::Dense(vector),
                using: Some(model.id.to_owned()),
            }))),
            with_payload: include(field),
            ..QueryRequest::new(limit)
        })?;
        Ok(points
            .into_iter()
            .filter_map(|point| Some((point.payload?.0.get(field)?.as_str()?.to_owned(), point.score)))
            .collect())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub fn sticker_payloads(&self) -> Result<Vec<StickerPayload>, EdgeError> {
        let mut payloads = vec![];
        let mut offset = None;
        loop {
            let (records, next) = self.stickers.scroll(ScrollRequest {
                offset,
                limit: Some(SCROLL_PAGE),
                filter: None,
                with_payload: Some(WithPayloadInterface::Bool(true)),
                with_vector: WithVector::Bool(false),
                order_by: None,
            })?;
            for record in records {
                let payload = record.payload.map(|p| Value::Object(p.0)).unwrap_or_default();
                let strings = |key: &str| -> Vec<String> {
                    payload[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                };
                payloads.push(StickerPayload {
                    file_id: payload["file_id"].as_str().unwrap_or_default().to_owned(),
                    tags: strings("tags"),
                    emojis: strings("emojis"),
                    created_at: payload[NEWEST_FIELD].as_i64().unwrap_or_default() >> 32,
                    hidden: payload["hidden"].as_bool().unwrap_or_default(),
                });
            }
            match next {
                Some(next) => offset = Some(next),
                None => return Ok(payloads),
            }
        }
    }

    pub fn similar_ready(&self) -> bool {
        self.similar_ready.load(Ordering::Relaxed)
    }

    pub fn set_similar_ready(&self, ready: bool) {
        self.similar_ready.store(ready, Ordering::Relaxed);
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub fn refresh_similar_ready(&self) -> Result<(), EdgeError> {
        let with_vector = self.stickers.count(CountRequest {
            filter: Some(Filter::new_must(has_vector(SIMILARITY.id))),
            exact: true,
        })?;
        let ready =
            with_vector.saturating_sub(self.stickers.info()?.indexed_vectors_count) <= MAX_UNINDEXED_FOR_SIMILAR;
        self.set_similar_ready(ready);
        Ok(())
    }

    #[tracing::instrument(skip_all, err(Debug))]
    pub fn search(&self, query: &StickerQuery) -> Result<Vec<String>, EdgeError> {
        let start = Instant::now();
        let mut filter = Filter::new();
        let mut must: Vec<Condition> = query.tags.iter().map(|group| any("tags", group)).collect();
        if !query.emojis.is_empty() {
            must.push(any("emojis", &query.emojis));
        }
        let mut must_not = vec![Condition::Field(FieldCondition::new_match(
            path("hidden"),
            Match::new_value(ValueVariants::Bool(true)),
        ))];
        if !query.blacklist.is_empty() {
            must_not.push(any("tags", &query.blacklist));
        }
        if let Some(Like::Stickers { positive, negative }) = &query.like {
            must_not.extend(
                positive
                    .iter()
                    .chain(negative)
                    .map(|file_id| has_id(point_id(Collection::Stickers, file_id))),
            );
        } else if query.like.is_none() && must.is_empty() {
            must_not.push(Condition::IsEmpty(IsEmptyCondition::from(path("tags"))));
        }
        filter.must = (!must.is_empty()).then_some(must);
        filter.must_not = Some(must_not);

        let ids = match (&query.like, query.order) {
            (Some(like), _) => self.like(filter, like, query.offset, query.limit)?,
            (None, Order::Newest) => {
                self.ordered(filter, NEWEST_FIELD, Direction::Desc, None, query.offset, query.limit)?
            }
            (None, Order::Random { seed }) => {
                let start = u64::from_le_bytes(seed_start(seed)) % R_RANGE;
                let mut ids =
                    self.ordered(filter.clone(), R_FIELD, Direction::Asc, Some(start), query.offset, query.limit)?;
                if ids.len() < query.limit {
                    let first_part = if ids.is_empty() {
                        self.stickers.count(CountRequest {
                            filter: Some(with(&filter, range(Some(start), None))),
                            exact: true,
                        })?
                    } else {
                        query.offset + ids.len()
                    };
                    let offset = (query.offset + ids.len()).saturating_sub(first_part);
                    ids.extend(self.ordered(
                        with(&filter, range(None, Some(start))),
                        R_FIELD,
                        Direction::Asc,
                        None,
                        offset,
                        query.limit - ids.len(),
                    )?);
                }
                ids
            }
        };
        let kind = if let Some(Like::Text(_)) = query.like {
            "text"
        } else if query.like.is_some() {
            "similar"
        } else if query.tags.is_empty() && !query.emojis.is_empty() {
            "emoji"
        } else {
            "tag"
        };
        metrics::histogram!("fuzzle_edge_query_duration_seconds", "kind" => kind).record(start.elapsed().as_secs_f64());
        Ok(ids)
    }

    fn ordered(
        &self,
        filter: Filter,
        key: &str,
        direction: Direction,
        start_from: Option<u64>,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<String>, EdgeError> {
        let points = self.stickers.query(QueryRequest {
            query: Some(ScoringQuery::OrderBy(OrderBy {
                key: path(key),
                direction: Some(direction),
                start_from: start_from.map(i64::try_from).transpose()?.map(StartFrom::Integer),
            })),
            filter: Some(filter),
            with_payload: include("file_id"),
            offset,
            ..QueryRequest::new(limit)
        })?;
        Ok(file_ids(points))
    }

    fn like(&self, filter: Filter, like: &Like, offset: usize, limit: usize) -> Result<Vec<String>, EdgeError> {
        let using = Some(SIMILARITY.id.to_owned());
        let query = match like {
            Like::Text(vector) => QueryEnum::Nearest(NamedQuery {
                query: VectorInternal::Dense(vector.clone()),
                using,
            }),
            Like::Stickers { positive, negative } => {
                let names = positive.iter().chain(negative).cloned().collect::<Vec<_>>();
                let mut vectors: HashMap<String, Vec<f32>> = self
                    .vectors(Collection::Stickers, &SIMILARITY, &names)?
                    .into_iter()
                    .collect();
                let positives = positive
                    .iter()
                    .filter_map(|name| vectors.remove(name))
                    .collect::<Vec<_>>();
                let negatives = negative
                    .iter()
                    .filter_map(|name| vectors.remove(name))
                    .collect::<Vec<_>>();
                match (positives.as_slice(), negatives.is_empty()) {
                    ([], _) => return Ok(vec![]),
                    ([vector], true) => QueryEnum::Nearest(NamedQuery {
                        query: VectorInternal::Dense(vector.clone()),
                        using,
                    }),
                    _ => QueryEnum::RecommendBestScore(NamedQuery {
                        query: RecommendQuery::new(
                            positives.into_iter().map(VectorInternal::Dense).collect(),
                            negatives.into_iter().map(VectorInternal::Dense).collect(),
                        ),
                        using,
                    }),
                }
            }
        };
        let points = self.stickers.query(QueryRequest {
            query: Some(ScoringQuery::Vector(query)),
            filter: Some(filter),
            with_payload: include("file_id"),
            offset,
            ..QueryRequest::new(limit)
        })?;
        Ok(file_ids(points))
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub fn counts(&self, collection: Collection) -> Result<CollectionCounts, EdgeError> {
        let shard = self.shard(collection);
        let names: Vec<String> = shard.config().vectors.keys().cloned().collect();
        let count = |filter: Option<Filter>| shard.count(CountRequest { filter, exact: true });
        let mut with_vector = vec![];
        for model in models::edge_models().filter(|model| names.iter().any(|n| n == model.id)) {
            with_vector.push((model.id, count(Some(Filter::new_must(has_vector(model.id))))?));
        }
        let without = Filter {
            must_not: Some(names.iter().map(|name| has_vector(name)).collect()),
            ..Filter::new()
        };
        Ok(CollectionCounts {
            points: count(None)?,
            with_vector,
            without_vector: count(Some(without))?,
        })
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub fn optimize(&self) -> Result<(), EdgeError> {
        let mut result = Ok(());
        for collection in Collection::ALL {
            let shard = self.shard(collection);
            let optimized = loop {
                match shard.optimize() {
                    Ok(true) => {}
                    done => break done,
                }
            };
            result = result.and_then(|_| optimized.and_then(|_| shard.flush()));
        }
        Ok(result?)
    }

    fn exists(&self, collection: Collection, id: PointId) -> Result<bool, EdgeError> {
        let found = self.shard(collection).retrieve(RetrieveRequest {
            point_ids: vec![id],
            with_payload: Some(WithPayloadInterface::Bool(false)),
            with_vector: Some(WithVector::Bool(false)),
        })?;
        Ok(!found.is_empty())
    }
}

#[derive(Clone, Default)]
pub struct EdgeIndex(Option<Arc<Edge>>);

impl EdgeIndex {
    pub fn open(dir: Option<PathBuf>) -> Result<Self, EdgeError> {
        let Some(dir) = dir else { return Ok(Self(None)) };
        std::fs::create_dir_all(&dir)?;
        Ok(Self(Some(Arc::new(Edge::open(&dir)?))))
    }

    #[must_use]
    pub const fn is_configured(&self) -> bool {
        self.0.is_some()
    }

    #[must_use]
    pub fn created(&self) -> bool {
        self.0.as_ref().is_some_and(|edge| edge.created())
    }

    pub fn blocking<T>(&self, unconfigured: T, f: impl FnOnce(&Edge) -> Result<T, EdgeError>) -> Result<T, EdgeError> {
        self.0.as_ref().map_or_else(|| Ok(unconfigured), |edge| f(edge))
    }

    pub async fn run<T: Send + 'static>(
        &self,
        unconfigured: T,
        f: impl FnOnce(&Edge) -> Result<T, EdgeError> + Send + 'static,
    ) -> Result<T, EdgeError> {
        let Some(edge) = self.0.clone() else {
            return Ok(unconfigured);
        };
        let span = tracing::Span::current();
        env::blocking(move || span.in_scope(|| f(&edge)))
            .await
            .map_err(|e| EdgeError(e.to_string()))?
    }
}

fn open_shard(dir: &Path, on_disk: bool, indexes: Vec<(&str, PayloadSchemaParams)>) -> Result<EdgeShard, EdgeError> {
    match std::fs::remove_dir_all(dir.join("temp_segments")) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let single_threaded = env::single_threaded();
    let optimizers = EdgeOptimizersConfig {
        default_segment_number: Some(if single_threaded { 1 } else { 16 }),
        ..Default::default()
    };
    let hnsw = HnswIndexConfig {
        max_indexing_threads: if single_threaded { 1 } else { 3 },
        ..Default::default()
    };
    let payload_in_ram = || {
        EdgeConfigBuilder::new()
            .payload_memory(Memory::Cached)
            .optimizers(optimizers.clone())
            .hnsw_config(hnsw)
    };
    let shard = if dir.exists() {
        EdgeShard::load(dir, Some(payload_in_ram().build()))?
    } else {
        std::fs::create_dir_all(dir)?;
        let mut config = payload_in_ram();
        for model in models::edge_models() {
            config = config.vector(model.id, vector_params(model, on_disk));
        }
        EdgeShard::new(dir, config.build())?
    };
    let existing = shard.info()?.payload_schema;
    for (key, schema) in indexes
        .into_iter()
        .filter(|(key, _)| !existing.contains_key(&path(key)))
    {
        shard.update(UpdateOperation::FieldIndexOperation(FieldIndexOperations::CreateIndex(CreateIndex {
            field_name: path(key),
            field_schema: Some(PayloadFieldSchema::FieldParams(schema)),
        })))?;
    }
    let existing: Vec<String> = shard.config().vectors.keys().cloned().collect();
    for model in models::edge_models().filter(|model| !existing.iter().any(|name| name == model.id)) {
        let config: VectorNameConfig =
            serde_json::from_value(json!({ "dense": { "size": model.dimensions, "distance": "Cosine" } }))
                .map_err(|e| EdgeError(e.to_string()))?;
        shard.update(UpdateOperation::VectorNameOperation(VectorNameOperations::CreateVectorName(
            CreateVectorName { vector_name: model.id.to_owned(), config },
        )))?;
    }
    for name in existing
        .iter()
        .filter(|name| !models::edge_models().any(|model| model.id == *name))
    {
        shard.update(UpdateOperation::VectorNameOperation(VectorNameOperations::DeleteVectorName(
            DeleteVectorName { vector_name: name.clone() },
        )))?;
    }
    Ok(shard)
}

fn vector_params(model: &EmbeddingModel, on_disk: bool) -> EdgeVectorParams {
    let params = EdgeVectorParamsBuilder::new(model.dimensions, Distance::Cosine);
    if !on_disk {
        return params.build();
    }
    let int8: QuantizationConfig = serde_json::from_value(json!({ "scalar": { "type": "int8", "memory": "pinned" } }))
        .unwrap_or_else(|_| unreachable!("a valid quantization config"));
    params.memory(Memory::Cold).quantization_config(int8).build()
}

fn upsert(
    shard: &EdgeShard,
    id: PointId,
    vectors: HashMap<String, VectorPersisted>,
    payload: Value,
) -> Result<(), EdgeError> {
    shard.update(UpdateOperation::PointOperation(PointOperations::UpsertPoints(PointInsertOperations::PointsList(
        vec![PointStructPersisted {
            id,
            vector: VectorStructPersisted::Named(vectors),
            payload: Some(to_payload(payload)),
        }],
    ))))?;
    Ok(())
}

fn file_ids(points: Vec<ScoredPoint>) -> Vec<String> {
    points
        .into_iter()
        .filter_map(|point| {
            point
                .payload
                .and_then(|p| p.0.get("file_id").and_then(Value::as_str).map(str::to_owned))
        })
        .collect()
}

fn to_payload(value: Value) -> Payload {
    match value {
        Value::Object(map) => Payload(map),
        _ => Payload::default(),
    }
}

#[must_use]
pub fn point_id(collection: Collection, name: &str) -> PointId {
    let uuid =
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, format!("fuzzle:{}:{name}", collection.point_kind()).as_bytes());
    PointId::Uuid(qdrant_edge::external::uuid::Uuid::from_bytes(uuid.into_bytes()))
}

fn id_bytes(id: PointId) -> [u8; 16] {
    match id {
        PointId::Uuid(uuid) => *uuid.as_bytes(),
        PointId::NumId(n) => u128::from(n).to_le_bytes(),
    }
}

fn random_order(id: PointId) -> u64 {
    u64::from_le_bytes(id_bytes(id)[..8].try_into().unwrap_or_default()) % R_RANGE
}

fn newest_order(id: PointId, created_at: i64) -> i64 {
    (created_at << 32) | i64::from(u32::from_le_bytes(id_bytes(id)[8..12].try_into().unwrap_or_default()))
}

fn seed_start(seed: i64) -> [u8; 8] {
    let uuid = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, format!("fuzzle:random-seed:{seed}").as_bytes());
    uuid.as_bytes()[..8].try_into().unwrap_or_default()
}

fn path(key: &str) -> JsonPath {
    key.parse()
        .unwrap_or_else(|_| unreachable!("static payload keys parse"))
}

fn any(key: &str, values: &[String]) -> Condition {
    Condition::Field(FieldCondition::new_match(
        path(key),
        Match::new_any(AnyVariants::Strings(values.iter().cloned().collect())),
    ))
}

fn has_vector(name: &str) -> Condition {
    Condition::HasVector(HasVectorCondition { has_vector: name.to_owned() })
}

fn has_id(id: PointId) -> Condition {
    Condition::HasId(HasIdCondition::from(ahash::AHashSet::from_iter([id])))
}

fn range(gte: Option<u64>, lt: Option<u64>) -> Condition {
    let float = |v: Option<u64>| v.map(|v| OrderedFloat(v as f64));
    Condition::Field(FieldCondition::new_range(
        path(R_FIELD),
        Range {
            gte: float(gte),
            lt: float(lt),
            gt: None,
            lte: None,
        },
    ))
}

fn with(filter: &Filter, condition: Condition) -> Filter {
    let mut filter = filter.clone();
    filter.must.get_or_insert_with(Vec::new).push(condition);
    filter
}

fn include(field: &str) -> WithPayloadInterface {
    WithPayloadInterface::Selector(PayloadSelector::Include(PayloadSelectorInclude { include: vec![path(field)] }))
}
