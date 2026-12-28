use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use chrono::NaiveDateTime;
use env::{Clock, Env};
use itertools::Itertools;
use search::{Collection, EdgeIndex, Like, StickerPayload, StickerQuery};

use crate::{background_tasks::TagManagerService, bot::InternalError, embedding_models, inference::Inference};

use db::{Database, JobKind, Order, Sticker, retry_delay};

const PAYLOAD_BATCH: i64 = 1_000;
const POINT_BATCH: i64 = 100;
const TEXT_VECTORS: usize = 10_000;
const PICTURE_VECTORS: usize = 1_000;

#[derive(Clone)]
pub struct EdgeService<E: Env> {
    env: E,
    database: Database,
    edge: EdgeIndex,
    tag_manager: TagManagerService,
    inference: Inference<E>,
    text_vectors: Arc<Mutex<Vectors>>,
    picture_vectors: Arc<Mutex<Vectors>>,
}

#[derive(Default)]
struct Vectors {
    vectors: HashMap<String, Vec<f32>>,
    oldest_first: VecDeque<String>,
}

impl Vectors {
    fn insert(&mut self, key: String, vector: Vec<f32>, capacity: usize) {
        if self.vectors.insert(key.clone(), vector).is_none() {
            self.oldest_first.push_back(key);
        }
        if self.oldest_first.len() > capacity
            && let Some(oldest) = self.oldest_first.pop_front()
        {
            self.vectors.remove(&oldest);
        }
    }
}

impl<E: Env> EdgeService<E> {
    pub fn new(
        env: E,
        database: Database,
        edge: EdgeIndex,
        tag_manager: TagManagerService,
        inference: Inference<E>,
    ) -> Self {
        Self {
            env,
            database,
            edge,
            tag_manager,
            inference,
            text_vectors: Arc::default(),
            picture_vectors: Arc::default(),
        }
    }

    pub const fn index(&self) -> &EdgeIndex {
        &self.edge
    }

    fn now(&self) -> NaiveDateTime {
        self.env.clock().now().naive_utc()
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn find_stickers(
        &self,
        tags: Vec<String>,
        blacklist: Vec<String>,
        emojis: Vec<String>,
        limit: usize,
        offset: usize,
        order: Order,
    ) -> Result<Vec<Sticker>, InternalError> {
        let order = match order {
            Order::LatestFirst => search::Order::Newest,
            Order::Random { seed } => search::Order::Random { seed: seed.into() },
        };
        self.search(StickerQuery {
            order,
            ..self.query(&tags, &blacklist, emojis, limit, offset)
        })
        .await
    }

    /// `None` until the similarity index is ready
    #[tracing::instrument(skip(self, like), err(Debug))]
    pub async fn find_like(
        &self,
        like: Like,
        tags: Vec<String>,
        blacklist: Vec<String>,
        emojis: Vec<String>,
        limit: usize,
        offset: usize,
    ) -> Result<Option<Vec<Sticker>>, InternalError> {
        if !self.edge.blocking(true, |edge| Ok(edge.similar_ready()))? {
            return Ok(None);
        }
        Ok(Some(
            self.search(StickerQuery {
                like: Some(like),
                ..self.query(&tags, &blacklist, emojis, limit, offset)
            })
            .await?,
        ))
    }

    pub async fn text_like(&self, text: String) -> Result<Like, InternalError> {
        let cached = self
            .text_vectors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .vectors
            .get(&text)
            .cloned();
        if let Some(vector) = cached {
            return Ok(Like::Text(vector));
        }
        let vector = self.inference.text(&embedding_models::SIMILARITY, text.clone()).await?;
        self.text_vectors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(text, vector.clone(), TEXT_VECTORS);
        Ok(Like::Text(vector))
    }

    pub fn add_picture_vector(&self, picture_id: String, vector: Vec<f32>) {
        self.picture_vectors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(picture_id, vector, PICTURE_VECTORS);
    }

    pub fn picture_like(&self, picture_id: &str) -> Option<Like> {
        let vectors = self.picture_vectors.lock().unwrap_or_else(PoisonError::into_inner);
        vectors.vectors.get(picture_id).cloned().map(Like::Text)
    }

    pub async fn without_vector(&self, kind: JobKind, names: Vec<String>) -> Result<Vec<String>, InternalError> {
        if kind == JobKind::EmbedPicture {
            return Ok(names
                .into_iter()
                .filter(|name| {
                    name.split_once(':')
                        .is_none_or(|(picture_id, _)| self.picture_like(picture_id).is_none())
                })
                .collect());
        }
        Ok(self
            .edge
            .run(names.clone(), move |edge| {
                let mut missing = vec![];
                for name in names {
                    if !edge.has_vector(Collection::Stickers, &name, &embedding_models::SIMILARITY)? {
                        missing.push(name);
                    }
                }
                Ok(missing)
            })
            .await?)
    }

    fn query(
        &self,
        tags: &[String],
        blacklist: &[String],
        emojis: Vec<String>,
        limit: usize,
        offset: usize,
    ) -> StickerQuery {
        StickerQuery {
            tags: tags.iter().map(|tag| self.tag_manager.implied_by(tag)).collect(),
            blacklist: blacklist
                .iter()
                .flat_map(|tag| self.tag_manager.implied_by(tag))
                .unique()
                .collect(),
            emojis,
            order: search::Order::Newest,
            like: None,
            limit,
            offset,
        }
    }

    async fn search(&self, query: StickerQuery) -> Result<Vec<Sticker>, InternalError> {
        let files = self.edge.run(vec![], move |edge| edge.search(&query)).await?;
        Ok(self.database.get_first_stickers(files).await?)
    }

    pub async fn step(&self) -> Result<bool, InternalError> {
        let now = self.now();
        let jobs = self
            .database
            .next_jobs(&[JobKind::EdgePoint], &[""], &[], now, POINT_BATCH)
            .await?;
        if jobs.is_empty() {
            return self.backfill_payloads(now).await;
        }
        match self
            .write_points(jobs.iter().map(|job| job.target.clone()).collect())
            .await
        {
            Ok(()) => {
                for job in &jobs {
                    self.database.finish_job(job).await?;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Edge point writes failed, retrying later");
                for job in &jobs {
                    self.database
                        .retry_job(job.id, job.attempts + 1, now + retry_delay(job.attempts + 1))
                        .await?;
                }
            }
        }
        Ok(true)
    }

    pub async fn write_points(&self, file_ids: Vec<String>) -> Result<(), InternalError> {
        let payloads: Vec<StickerPayload> = self
            .database
            .get_edge_payloads(file_ids.clone())
            .await?
            .into_iter()
            .map(|row| StickerPayload {
                file_id: row.file_id,
                tags: row.tags,
                emojis: row.emojis,
                created_at: row.created_at,
                hidden: row.hidden,
            })
            .collect();
        self.edge
            .run((), move |edge| {
                for file_id in file_ids {
                    match payloads.iter().find(|payload| payload.file_id == file_id) {
                        Some(payload) => edge.write_sticker(payload)?,
                        None => edge.delete(Collection::Stickers, &file_id)?,
                    }
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    async fn backfill_payloads(&self, now: NaiveDateTime) -> Result<bool, InternalError> {
        let Some(files) = self.database.next_edge_payload_files(PAYLOAD_BATCH).await? else {
            return Ok(false);
        };
        let Some(last) = files.last().cloned() else {
            self.database.set_edge_payload_cursor(None, now).await?;
            tracing::info!("Edge payload backfill done");
            self.maintain().await?;
            return Ok(false);
        };
        self.write_points(files).await?;
        self.database.set_edge_payload_cursor(Some(last), now).await?;
        Ok(true)
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn maintain(&self) -> Result<(), InternalError> {
        let start = Instant::now();
        self.edge.run((), |edge| edge.optimize()).await?;
        metrics::histogram!("fuzzle_edge_optimize_duration_seconds").record(start.elapsed().as_secs_f64());
        metrics::gauge!("fuzzle_edge_optimized_at_seconds").set(self.env.clock().now().timestamp() as f64);
        for collection in Collection::ALL {
            let counts = self
                .edge
                .run(Default::default(), move |edge| edge.counts(collection))
                .await?;
            let name = collection.name();
            metrics::gauge!("fuzzle_edge_points", "collection" => name).set(counts.points as f64);
            metrics::gauge!("fuzzle_edge_points_without_vector", "collection" => name)
                .set(counts.without_vector as f64);
            for (model, count) in counts.with_vector {
                metrics::gauge!("fuzzle_edge_vectors", "collection" => name, "model" => model).set(count as f64);
            }
        }
        Ok(())
    }
}
