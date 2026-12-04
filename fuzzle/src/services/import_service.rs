use env::{Clock, Env};
use std::{collections::HashSet, sync::Arc};

use chrono::{NaiveDateTime, TimeDelta};
use itertools::Itertools;
use regex::Regex;
use telegram::{TelegramFileId, UserId};
use tokio::task;
use search::{
    Collection,
    models::{EmbeddingModel, Store},
};
use tracing::Instrument;

use crate::{
    AutoBan, Config,
    bot::{BotError, InternalError, Telegram, UserError},
    classifiers::moderation::Band,
    database::{BanReason, Database, DatabaseError, Job, JobKind, MAX_ATTEMPTS, Priority, StickerType, retry_delay},
    embedding_models,
    fmetrics::sample,
    inference::Inference,
    qdrant::VectorDatabase,
    services::{EdgeService, ExternalTelegramService, ModelService},
    sticker::{Histogram, automerge, calculate_color_histogram, calculate_sticker_file_hash, fetch_sticker_file},
    util::{Emoji, FloatIteratorExt, StickerFileId, StickerId, StickerSetId, decode_sticker_set_id},
};

const BACKFILL_QUEUED: i64 = 1_000;
const TAG_BATCH: i64 = 32;

#[derive(Clone)]
pub struct ImportService<E: Env> {
    pub(super) env: E,
    pub(super) database: Database,
    pub(super) config: Arc<Config>,
    telegram: Telegram<E>,
    pub(super) vector_db: VectorDatabase,
    tg_service: ExternalTelegramService<E>,
    inference: Inference<E>,
    pub(super) edge: EdgeService<E>,
    pub(super) model: ModelService<E>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedStep {
    Idle,
    Ran,
    Waiting,
}

impl<E: Env> ImportService<E> {
    pub fn new(
        env: E,
        database: Database,
        config: Arc<Config>,
        telegram: Telegram<E>,
        vector_db: VectorDatabase,
        tg_service: ExternalTelegramService<E>,
        inference: Inference<E>,
        edge: EdgeService<E>,
        model: ModelService<E>,
    ) -> Self {
        Self {
            env,
            database,
            config,
            telegram,
            vector_db,
            tg_service,
            inference,
            edge,
            model,
        }
    }

    fn now(&self) -> NaiveDateTime {
        self.env.clock().now().naive_utc()
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn queue_fetch(
        &self,
        set_id: &StickerSetId,
        priority: Priority,
        user_id: Option<UserId>,
        telegram_pack_id: Option<i64>,
    ) -> Result<(), DatabaseError> {
        self.database
            .queue_job(JobKind::Fetch, set_id.to_string(), "", priority, user_id, telegram_pack_id, self.now())
            .await
    }

    async fn queue_embed(&self, file_id: &StickerFileId, model: &'static EmbeddingModel, priority: Priority, user_id: Option<UserId>) -> Result<(), DatabaseError> {
        self.database.queue_job(JobKind::Embed, file_id.to_string(), model.id, priority, user_id, None, self.now()).await
    }

    pub async fn has_similarity_vector_or_queue(&self, file_id: &StickerFileId, user_id: UserId) -> Result<bool, InternalError> {
        let model = &embedding_models::SIMILARITY_PREVIEW;
        let file = file_id.to_string();
        if self.edge.index().run(false, move |edge| edge.has_vector(Collection::Stickers, &file, model)).await? {
            return Ok(true);
        }
        self.queue_embed(file_id, model, Priority::Person, Some(user_id)).await?;
        Ok(false)
    }

    async fn queue_embeds(&self, file_id: &StickerFileId, priority: Priority, user_id: Option<UserId>) -> Result<(), DatabaseError> {
        for model in embedding_models::ACTIVE {
            self.queue_embed(file_id, model, priority, user_id).await?;
        }
        Ok(())
    }

    pub(super) fn store_configured(&self, store: Store) -> bool {
        match store {
            Store::Server => !self.config.vector_db_url.is_empty(),
            Store::Edge => self.edge.index().is_configured(),
        }
    }

    async fn missing_vectors(&self, model: &'static EmbeddingModel, files: Vec<StickerFileId>) -> Result<Vec<StickerFileId>, InternalError> {
        match model.store {
            Store::Server => Ok(self.vector_db.find_missing_stickers(files).await?),
            Store::Edge => Ok(self
                .edge
                .index()
                .run(vec![], move |edge| {
                    let mut missing = vec![];
                    for file in files {
                        if !edge.has_vector(Collection::Stickers, &file, model)? {
                            missing.push(file);
                        }
                    }
                    Ok(missing)
                })
                .await?),
        }
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn refetch_if_stale(&self, set_id: &StickerSetId, user_id: Option<UserId>) -> Result<(), DatabaseError> {
        let last_fetched = self.database.get_sticker_set_by_id(set_id).await?.and_then(|set| set.last_fetched);
        if last_fetched.is_none_or(|last| self.now() - last >= TimeDelta::days(1)) {
            self.queue_fetch(set_id, Priority::Person, user_id, None).await?;
        }
        Ok(())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn schedule_step(&self) -> Result<usize, InternalError> {
        let queued = self.database.queue_due_refetches(self.now()).await?;
        self.database.delete_backfills_except(embedding_models::edge_models().map(|model| model.id).collect()).await?;
        if self.edge.index().is_configured() {
            for model in embedding_models::edge_models() {
                self.database.backfill_step(model.id, BACKFILL_QUEUED, self.now()).await?;
                self.queue_tag_embeds(model).await?;
            }
        }
        let counts = self.database.count_waiting_jobs().await?;
        for kind in JobKind::ALL {
            let name = kind.label();
            for priority in 1..=4 {
                let count = counts.iter().find(|c| c.0 == kind as i64 && c.1 == priority).map_or(0, |c| c.2);
                metrics::gauge!("fuzzle_jobs_waiting", "kind" => name, "priority" => priority.to_string()).set(count as f64);
            }
        }
        Ok(queued)
    }

    pub async fn fetch_step(&self) -> Result<bool, DatabaseError> {
        if self.config.is_readonly {
            return Ok(false);
        }
        let now = self.now();
        let Some(job) = self.database.next_job(&[JobKind::Fetch], &[""], now).await? else {
            return Ok(false);
        };
        let span = tracing::info_span!("fetch_job", set_id = job.target, priority = ?job.priority, custom.keep_trace = sample(0.01));
        match self.fetch_set(&job).instrument(span).await {
            Ok(()) => self.database.delete_job(job.id).await?,
            Err(error) => self.retry_or_drop(&job, JobKind::Fetch, &error, now).await?,
        }
        Ok(true)
    }

    pub async fn embed_step(&self) -> Result<EmbedStep, DatabaseError> {
        let now = self.now();
        let models = embedding_models::ACTIVE.iter().filter(|model| self.store_configured(model.store)).map(|model| model.id).collect_vec();
        let Some(job) = self.database.next_job(&[JobKind::Embed, JobKind::EmbedBanned, JobKind::EmbedTag], &models, now).await? else {
            return Ok(EmbedStep::Idle);
        };
        let Some(model) = embedding_models::by_id(&job.model) else {
            self.database.delete_job(job.id).await?;
            return Ok(EmbedStep::Ran);
        };
        let span = tracing::info_span!("embed_job", target = job.target, model = model.id, priority = ?job.priority, custom.keep_trace = sample(0.01));
        let work = async {
            match job.kind {
                JobKind::EmbedBanned => self.embed_banned(&job, model).await,
                JobKind::EmbedTag => self.embed_tags(&job, model, now).await,
                _ => self.embed_file(&job, model).await,
            }
        };
        match work.instrument(span).await {
            Ok(()) => self.database.delete_job(job.id).await?,
            Err(InternalError::Inference(error)) if error.is_waiting() => {
                tracing::info!(%error, "embed jobs wait for the inference service");
                return Ok(EmbedStep::Waiting);
            }
            Err(error) => self.retry_or_drop(&job, JobKind::Embed, &error, now).await?,
        }
        Ok(EmbedStep::Ran)
    }

    async fn retry_or_drop(&self, job: &Job, kind: JobKind, error: &InternalError, now: NaiveDateTime) -> Result<(), DatabaseError> {
        let attempts = job.attempts + 1;
        if attempts < MAX_ATTEMPTS {
            tracing::warn!(?kind, target = job.target, attempts, %error, "job failed, retrying later");
            return self.database.retry_job(job.id, attempts, now + retry_delay(attempts)).await;
        }
        tracing::error!(?kind, target = job.target, attempts, %error, "job dropped");
        metrics::counter!("fuzzle_jobs_dropped_total", "kind" => format!("{kind:?}")).increment(1);
        self.database.delete_job(job.id).await?;
        if kind == JobKind::Fetch {
            self.database.postpone_fetch(job.target.clone(), now).await?;
        }
        Ok(())
    }

    async fn fetch_set(&self, job: &Job) -> Result<(), InternalError> {
        let set_id = StickerSetId::from(&job.target);
        let set = match self.telegram.get_sticker_set(&job.target).await {
            Ok(set) => set,
            Err(e) if e.is_sticker_set_invalid() => {
                // TODO: due to case sensitivity, this might not actually delete the set
                self.database.delete_sticker_set(&set_id).await?;
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        let has_been_renamed = job.target != set.name;
        let set_id = StickerSetId::from(&set.name);
        if !set.is_regular() {
            self.database.delete_sticker_set(&set_id).await?;
            return Ok(()); // ignore custom emojis as the bot is unable to send those
        }
        if has_been_renamed {
            tracing::info!("set with (almost) same name got recreated");
            self.database.upsert_sticker_set(&set_id, job.user_id).await?;
            self.database.delete_sticker_set(&set_id).await?;
        }
        let changed = self.save_set(&set, job).await?;
        self.database.set_fetched(set.name, changed, self.now()).await?;
        Ok(())
    }

    /// true if changed
    async fn save_set(&self, set: &telegram::StickerSet, job: &Job) -> Result<bool, InternalError> {
        let set_id = StickerSetId::from(&set.name);
        let before = self.database.get_sticker_set_by_id(&set_id).await?;
        let mut changed = before.as_ref().is_none_or(|before| before.title.as_deref() != Some(&set.title));

        self.database.upsert_sticker_set_with_title(&set_id, &set.title, job.user_id).await?;

        if self.database.get_sticker_set_by_id(&set_id).await?.is_some_and(|set| set.telegram_pack_id.is_none()) {
            // TODO: also periodically check if the owner is still the same (one user could delete a pack and another could create a new one with the same name)
            let numeric_set_id = match job.telegram_pack_id {
                Some(id) => Some(id),
                None => self.tg_service.get_sticker_pack_id(set.name.clone()).await.map(|r| r.telegram_pack_id),
            };
            if let Some(telegram_pack_id) = numeric_set_id {
                let creator_id = decode_sticker_set_id(telegram_pack_id)?.owner_id;
                self.database.upsert_sticker_set_with_creator(&set_id, creator_id, job.user_id).await?;
                self.database.set_telegram_pack_id(&set_id, telegram_pack_id).await?;
            }
        }

        let saved_stickers = self.database.get_all_stickers_in_set(&set_id).await?;

        let re = Regex::new(r"(\W|^)@([_a-zA-Z0-9]+)\b").expect("static regex to compile");
        for (_, [_, username]) in re.captures_iter(&set.title).map(|c| c.extract()) {
            self.database.add_username(username).await?;
        }

        if self.config.is_readonly {
            return Ok(changed);
        }

        for sticker in set.stickers.iter().filter(|s| saved_stickers.iter().all(|saved| *saved.id != s.file_unique_id)) {
            changed = true;
            self.import_new_sticker(sticker, &set_id, job).await?;
        }
        for saved in &saved_stickers {
            let Some(s) = set.stickers.iter().find(|s| s.file_unique_id == *saved.id) else {
                continue;
            };
            let emoji = s.emoji.as_ref().map(|e| Emoji::new_from_string_single(e).to_string_without_variant());
            if emoji != saved.emoji {
                changed = true;
            }
            if s.file_id != saved.telegram_file_identifier || emoji != saved.emoji {
                // TODO: might be updated too frequently
                self.database.update_sticker(saved.id.clone(), s.file_id.clone(), emoji).await?;
                self.database.set_file_unavailable(saved.sticker_file_id.to_string(), false).await?;
            }
            let files = self.database.get_sticker_files_by_ids(&[saved.sticker_file_id.clone()]).await?;
            match files.first() {
                Some(file) if file.thumbnail_file_id.is_some() || s.thumbnail.is_none() => {}
                Some(_) => {
                    tracing::info!(set_id = %saved.sticker_set_id, "found previously non-imported thumbnail");
                    self.import_new_sticker(s, &set_id, job).await?;
                }
                None => self.import_new_sticker(s, &set_id, job).await?,
            }
        }

        for sticker in saved_stickers.iter().filter(|s| !set.stickers.iter().any(|s2| s2.file_unique_id == *s.id)) {
            changed = true;
            self.database.delete_sticker(&sticker.id).await?; // only deletes the sticker, not the file
        }

        let mut files = vec![];
        for sticker in &saved_stickers {
            if !self.database.is_file_unavailable(sticker.sticker_file_id.to_string()).await? {
                files.push(sticker.sticker_file_id.clone());
            }
        }
        for model in embedding_models::ACTIVE {
            if model.store == Store::Edge && !self.database.backfill_done(model.id).await? {
                continue;
            }
            match self.missing_vectors(model, files.clone()).await {
                Ok(missing) => {
                    for file_id in missing {
                        self.queue_embed(&file_id, model, job.priority, job.user_id).await?;
                    }
                }
                Err(error) => tracing::warn!(%error, model = model.id, "skipping the check for files without a vector"),
            }
        }

        self.possibly_auto_ban_set(&set_id, set.stickers.len()).await?;
        Ok(changed)
    }

    async fn import_new_sticker(&self, sticker: &telegram::Sticker, set_id: &StickerSetId, job: &Job) -> Result<(), InternalError> {
        match self.save_sticker(sticker, set_id).await {
            Ok(file_id) => self.queue_embeds(&file_id, job.priority, job.user_id).await?,
            Err(InternalError::Telegram(e)) if e.is_wrong_file_id() => tracing::warn!("invalid file_id for a sticker, continuing"),
            Err(InternalError::Database(DatabaseError::TryingToInsertRemovedSticker)) => tracing::info!("trying to insert removed sticker"),
            Err(other) => return Err(other),
        }
        Ok(())
    }

    // steps:
    // 1. user sends sticker pack link -> just queue the whole set in the worker and message the user when its done
    // 2. user sends individual sticker ->
    //        1. check if sticker is in database; if it is, queue the pack fetch in the worker; done
    //        2. if the sticker is not in the database, continue to step 3;
    //        3. try to insert the sticker set in the database (if it did not exist before, last_fetch should be null)
    //        4. download and hash the sticker file, and insert it into the database
    //        5. queue the whole set for crawling
    //        6. (bonus) if an error happens, still crawl the rest of the pack (some stickers don't load), and inform an admin about the error

    #[tracing::instrument(skip(self, sticker), fields(sticker_unique_id = sticker.file_unique_id))]
    pub async fn import_individual_sticker_and_queue_set(
        &self,
        sticker: telegram::Sticker,
        added_by_user_id: UserId,
    ) -> Result<(), BotError> {
        // TODO: should be internal error
        let set_id = sticker.set_name.clone().ok_or(UserError::StickerNotPartOfSet)?.into();
        let sticker_id = StickerId::from(&sticker.file_unique_id);

        if !sticker.is_regular() {
            return Err(UserError::UnsupportedStickerType.into());
        }

        if self.database.get_sticker_by_id(&sticker_id).await?.is_some() {
            self.refetch_if_stale(&set_id, Some(added_by_user_id)).await?;
            return Ok(());
        }

        if self.database.is_sticker_set_banned(&set_id).await? {
            return Err(UserError::StickerSetBanned.into()); // TODO: handle this even further up?
        }

        // sticker is not in database; ensure that the set exists before inserting the sticker
        self.database.upsert_sticker_set(&set_id, Some(added_by_user_id)).await?;
        tracing::info!("sticker not in database");

        if self.database.is_sticker_banned(&sticker_id).await? {
            return Err(UserError::StickerBanned.into()); // TODO: handle this even further up?
        }

        if self.config.is_readonly {
            return Ok(());
        }

        let file_id = self.save_sticker(&sticker, &set_id).await?;
        self.queue_embeds(&file_id, Priority::Person, Some(added_by_user_id)).await?;
        self.queue_fetch(&set_id, Priority::Person, Some(added_by_user_id), None).await?;
        Ok(())
    }

    #[tracing::instrument(skip(self, sticker))]
    async fn save_sticker(&self, sticker: &telegram::Sticker, set_name: &StickerSetId) -> Result<StickerFileId, InternalError> {
        let emoji = sticker.emoji.as_ref().map(Emoji::new_from_string_single);

        let (buf, _) = fetch_sticker_file(sticker.file_id.clone(), &self.telegram).await?;
        let thread_span = tracing::info_span!("spawn_blocking_calculate_sticker_file_hash").or_current();
        let file_hash = task::spawn_blocking(move || thread_span.in_scope(|| calculate_sticker_file_hash(buf))).await??;

        let canonical_file_hash = self.database.find_canonical_sticker_file_id(&file_hash).await?;

        let sticker_type = if sticker.is_animated {
            StickerType::Animated
        } else if sticker.is_video {
            StickerType::Video
        } else {
            StickerType::Static
        };
        self.database
            .create_file(&canonical_file_hash, sticker.thumbnail.as_ref().map(|t| t.file_id.clone()), sticker_type)
            .await?;
        self.database
            .create_sticker(
                &sticker.file_unique_id.clone().into(),
                &sticker.file_id,
                emoji,
                set_name,
                &canonical_file_hash,
            )
            .await?;
        Ok(canonical_file_hash)
    }

    async fn embed_file(&self, job: &Job, model: &'static EmbeddingModel) -> Result<(), InternalError> {
        let file_id = StickerFileId::from(job.target.clone());
        let Some(file) = self.database.get_sticker_files_by_ids(&[file_id.clone()]).await?.pop() else {
            return Ok(());
        };
        let Some(sticker) = self.database.get_some_sticker_by_file_id(&file_id).await? else {
            return Ok(());
        };
        if self.missing_vectors(model, vec![file_id.clone()]).await?.is_empty() {
            return Ok(());
        }
        let source = if file.sticker_type == StickerType::Static {
            Some(sticker.telegram_file_identifier.clone())
        } else {
            file.thumbnail_file_id.clone()
        };
        let Some(buf) = self.download_for_embedding(source).await? else {
            tracing::warn!(%file_id, "file unavailable, waiting for a new file id from the next refetch");
            return Ok(self.database.set_file_unavailable(file_id.to_string(), true).await?);
        };

        if model.store == Store::Edge {
            if !self.edge.index().run(true, {
                let file_id = file_id.to_string();
                move |edge| edge.exists_by_name(Collection::Stickers, &file_id)
            }).await? {
                self.edge.write_points(vec![file_id.to_string()]).await?;
            }
            let vector = self.inference.image(model, buf.clone().into()).await?;
            let score = (model.id == embedding_models::SIGLIP2_SO400M.id).then(|| self.model.moderation_score(&vector)).flatten();
            let mut vectors = vec![(model.id, vector)];
            if model.id == embedding_models::HISTOGRAM_WITH.id {
                let histogram: Vec<u8> = task::spawn_blocking(move || calculate_color_histogram(buf)).await??.into();
                vectors.push((embedding_models::COLOR_HISTOGRAM.id, histogram.into_iter().map(f32::from).collect()));
            }
            let name = file_id.to_string();
            self.edge.index().run((), move |edge| edge.write_vectors(Collection::Stickers, &name, vectors)).await?;
            if model.id == embedding_models::SIGLIP2_SO400M.id {
                self.database.refresh_files(vec![file_id.to_string()]).await?;
            }
            if let Some((score, band)) = score {
                self.moderate_new(&file_id, score, band).await?;
            }
            return Ok(());
        }

        let (histogram, vector) = self.embed_image(buf).await?;
        if self.possibly_auto_ban_sticker(vector.clone(), &sticker.id, &sticker.sticker_set_id, &file_id).await? {
            return Ok(());
        }
        self.vector_db.insert_sticker(vector, histogram.into(), file_id).await?;

        if file.sticker_type == StickerType::Static {
            // TODO: this might happen too frequently
            match automerge(&sticker.id, self.database.clone(), self.vector_db.clone(), &self.telegram).await {
                Err(InternalError::UnexpectedNone { type_name }) => tracing::warn!("a {type_name} is unexpectedly none"),
                other => other?,
            }
        }
        Ok(())
    }

    async fn embed_banned(&self, job: &Job, model: &'static EmbeddingModel) -> Result<(), InternalError> {
        let Some(banned) = self.database.get_banned_sticker_by_sticker_id(&StickerId::from(&job.target)).await? else {
            return Ok(());
        };
        let name = banned.sticker_file_id.to_string();
        if self.edge.index().run(true, { let name = name.clone(); move |edge| edge.has_vector(Collection::Banned, &name, model) }).await? {
            return Ok(());
        }
        let source = if banned.sticker_type == StickerType::Static { Some(banned.telegram_file_identifier) } else { banned.thumbnail_file_id };
        let Some(buf) = self.download_for_embedding(source).await? else {
            tracing::warn!(sticker_id = job.target, "banned sticker's file unavailable");
            return Ok(self.database.set_banned_file_unavailable(job.target.clone()).await?);
        };
        let vector = self.inference.image(model, buf.into()).await?;
        self.edge.index().run((), move |edge| edge.write_vectors(Collection::Banned, &name, vec![(model.id, vector)])).await?;
        Ok(())
    }

    async fn queue_tag_embeds(&self, model: &'static EmbeddingModel) -> Result<(), InternalError> {
        let names: HashSet<String> = self.database.tag_and_alias_names(None).await?.into_iter().collect();
        let (with_vector, points) = self
            .edge
            .index()
            .run(Default::default(), move |edge| Ok((edge.names(Collection::Tags, Some(model))?, edge.names(Collection::Tags, None)?)))
            .await?;
        let gone = points.into_iter().filter(|name| !names.contains(name)).collect_vec();
        self.edge
            .index()
            .run((), move |edge| gone.iter().try_for_each(|name| edge.delete(Collection::Tags, name)))
            .await?;
        let waiting: HashSet<String> = self.database.waiting_targets(JobKind::EmbedTag, model.id).await?.into_iter().collect();
        let missing = names.into_iter().filter(|name| !with_vector.contains(name) && !waiting.contains(name)).collect_vec();
        Ok(self.database.queue_jobs(JobKind::EmbedTag, missing, model.id, Priority::Maintenance, self.now()).await?)
    }

    async fn embed_tags(&self, job: &Job, model: &'static EmbeddingModel, now: NaiveDateTime) -> Result<(), InternalError> {
        let others = self.database.due_jobs_like(job, now, TAG_BATCH - 1).await?;
        let batch = [job.target.clone()].into_iter().chain(others.iter().map(|(_, name)| name.clone())).collect_vec();
        let names = self.database.tag_and_alias_names(Some(batch)).await?;
        if !names.is_empty() {
            let vectors = self.inference.texts(model, &names).await?;
            self.edge
                .index()
                .run((), move |edge| {
                    names.iter().zip(vectors).try_for_each(|(name, vector)| edge.write_vectors(Collection::Tags, name, vec![(model.id, vector)]))
                })
                .await?;
        }
        for (id, _) in others {
            self.database.delete_job(id).await?;
        }
        Ok(())
    }

    async fn download_for_embedding(&self, source: Option<TelegramFileId>) -> Result<Option<Vec<u8>>, InternalError> {
        let Some(source) = source else { return Ok(None) };
        match fetch_sticker_file(source, &self.telegram).await {
            Err(InternalError::Telegram(e)) if e.is_wrong_file_id() => Ok(None),
            result => Ok(Some(result?.0)),
        }
    }

    async fn embed_image(&self, buf: Vec<u8>) -> Result<(Histogram, Vec<f32>), InternalError> {
        let bytes = bytes::Bytes::from(buf.clone());
        let histogram = task::spawn_blocking(move || calculate_color_histogram(buf)).await??;
        Ok((histogram, self.inference.image(&embedding_models::QDRANT_SERVER, bytes).await?))
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn download_and_embed(
        &self,
        sticker_type: StickerType,
        telegram_file_identifier: &TelegramFileId,
        thumbnail_file_id: &Option<TelegramFileId>,
    ) -> Result<Vec<f32>, InternalError> {
        let source = if sticker_type == StickerType::Static {
            telegram_file_identifier.clone()
        } else {
            thumbnail_file_id
                .clone()
                .ok_or_else(|| anyhow::anyhow!("no thumbnail for {}, needed for the embedding", telegram_file_identifier.0))?
        };
        let (buf, _) = fetch_sticker_file(source, &self.telegram).await?;
        Ok(self.embed_image(buf).await?.1)
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn possibly_auto_ban_set(&self, sticker_set_id: &StickerSetId, set_sticker_count: usize) -> Result<bool, InternalError> {
        let banned_sticker_count = self.database.get_banned_sticker_count_for_set_id(sticker_set_id).await?;
        let remove = match self.config.auto_ban {
            AutoBan::Similarity => banned_sticker_count > 20 || banned_sticker_count as f32 > set_sticker_count as f32 * 0.3,
            AutoBan::Classifier => {
                let live = self.database.live_sticker_count_for_set_id(sticker_set_id.to_string()).await?;
                banned_sticker_count as f64 > (banned_sticker_count + live) as f64 * self.config.set_ban_share
            }
        };
        if remove {
            // more than 10 stickers banned or set consists of more than 30% of banned stickers
            self.ban_sticker_set(sticker_set_id, BanReason::Automatic).await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// the given sticker might exist in the main sticker table or not
    #[tracing::instrument(skip(self, clip_vector), err(Debug))]
    pub async fn possibly_auto_ban_sticker(
        &self,
        clip_vector: Vec<f32>,
        sticker_id: &StickerId,
        sticker_set_id: &StickerSetId,
        sticker_file_id: &StickerFileId,
    ) -> Result<bool, InternalError> {
        if self.config.auto_ban != AutoBan::Similarity || self.database.is_file_allowed(sticker_file_id).await? {
            return Ok(false);
        }
        if self.similarity_rule_bans(clip_vector, sticker_id, sticker_set_id).await? {
            tracing::info!(%sticker_id, "auto banning sticker");
            self.ban_sticker(sticker_id, 0.95, BanReason::Automatic).await?; // TODO: get rid of magic number
            return Ok(true);
        }
        Ok(false)
    }

    /// today's similarity rule, without acting on it
    pub async fn similarity_rule_bans(&self, clip_vector: Vec<f32>, sticker_id: &StickerId, sticker_set_id: &StickerSetId) -> Result<bool, InternalError> {
        // do not auto ban already tagged stickers
        let has_tags = !self.database.get_sticker_tags(sticker_id).await?.is_empty();
        if has_tags {
            return Ok(false);
        }
        let matches = self
            .vector_db
            .find_banned_stickers_given_vector(clip_vector.clone(), 5, Some(0.6))
            .await?;
        let Some(worst_score) = matches.iter().map(|m| m.score).fmin() else {
            return Ok(false);
        };
        let best_regular_matches = self.vector_db.find_stickers_given_vector(clip_vector.clone(), 100, 0, Some(worst_score)).await?;
        let best_regular_matches_len = best_regular_matches.len();

        let mut should_ban = false;
        for m in matches {
            if let Some(banned_sticker) = self.database.get_banned_sticker_by_sticker_file_id(&m.file_hash).await? {
                let score_banned_sticker = m.score;
                // TODO: get rid of the magic number; goal is to not call this too often; also move the vector db call outside the loop?

                // if the sticker under consideration for a ban matches a banned sticker closer than
                // the best match from a different set, also ban
                for m in &best_regular_matches {
                    let score_non_banned_sticker = m.score;
                    if score_non_banned_sticker < score_banned_sticker {
                        continue;
                    }
                    if let Some(matched_sticker) = self.database.get_some_sticker_by_file_id(&m.file_hash).await? {
                        if matched_sticker.sticker_set_id != *sticker_set_id {
                            tracing::info!(%score_banned_sticker, %score_non_banned_sticker, %sticker_id, %m.file_hash, %sticker_set_id, "sparing sticker, good match from other set");
                            return Ok(false);
                        }
                        let has_tags = !self.database.get_sticker_tags_by_file_id(&m.file_hash).await?.is_empty();
                        if has_tags {
                            tracing::info!(%score_banned_sticker, %score_non_banned_sticker, %sticker_id, %m.file_hash, "sparing sticker, got match with tags");
                            return Ok(false);
                        }
                    } else {
                        tracing::warn!(%m.file_hash, "could not find sticker");
                    }
                }
                tracing::info!(%banned_sticker.id, %banned_sticker.sticker_set_id, %score_banned_sticker, %best_regular_matches_len, %sticker_id, "sticker will be banned unless other matches are found");
                should_ban = true;
            }
        }
        Ok(should_ban)
    }

    /// ban set and record who is to blame for adding it
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_sticker_set(&self, set_id: &StickerSetId, reason: BanReason) -> Result<(), DatabaseError> {
        let set = self.database.get_sticker_set_by_id(set_id).await?;
        self.database.delete_sticker_set(set_id).await?;
        self.database.ban_set(set_id, set.and_then(|set| set.added_by_user_id), reason, self.now()).await?;
        Ok(())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn unban_sticker_set(&self, set_id: &StickerSetId) -> Result<(), DatabaseError> {
        let original_adder = self.database.unban_set(set_id).await?;
        self.database.upsert_sticker_set(set_id, original_adder).await?;
        self.queue_fetch(set_id, Priority::Person, original_adder, None).await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_sticker(&self, sticker_id: &StickerId, clip_max_match_distance: f32, ban_reason: BanReason) -> Result<(), InternalError> {
        let sticker = self.database.get_sticker_by_id(sticker_id).await?.ok_or_else(|| anyhow::anyhow!("sticker {sticker_id} not found"))?;
        self.ban_file(&sticker.sticker_file_id, clip_max_match_distance, ban_reason).await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_file(&self, file_id: &StickerFileId, clip_max_match_distance: f32, ban_reason: BanReason) -> Result<(), InternalError> {
        let Some(sticker) = self.database.get_some_sticker_by_file_id(file_id).await? else {
            return Ok(());
        };
        if self.store_configured(Store::Server) {
            let sticker_file = self.database.get_sticker_file_by_sticker_id(&sticker.id).await?.ok_or_else(|| anyhow::anyhow!("sticker file {file_id} not found"))?;
            let clip_vector = match self.vector_db.get_sticker_clip_vector(file_id.clone()).await? {
                Some(v) => v,
                None => self.download_and_embed(sticker_file.sticker_type, &sticker.telegram_file_identifier, &sticker_file.thumbnail_file_id).await?,
            };
            self.vector_db.insert_banned_sticker(clip_vector, file_id.clone()).await?;
            self.vector_db.delete_stickers(vec![file_id.clone()]).await?;
        }
        let banned = self.database.ban_file(file_id, clip_max_match_distance, ban_reason, self.now()).await?;
        for (sticker_id, _) in &banned {
            for model in embedding_models::edge_models() {
                self.database.queue_job(JobKind::EmbedBanned, sticker_id.to_string(), model.id, Priority::Person, None, None, self.now()).await?;
            }
        }
        let sets: Vec<StickerSetId> = banned.into_iter().map(|(_, set_id)| set_id).unique().collect();
        for set_id in &sets {
            let count = self.database.get_all_stickers_in_set(set_id).await?.len();
            self.possibly_auto_ban_set(set_id, count).await?;
        }
        Ok(())
    }

    async fn ban_room(&self) -> Result<i64, InternalError> {
        let today = self.now().date().and_time(chrono::NaiveTime::MIN);
        Ok(self.config.auto_ban_cap - self.database.classifier_bans_since(today).await?)
    }

    async fn moderate_new(&self, file_id: &StickerFileId, score: f32, band: Band) -> Result<(), InternalError> {
        self.database.set_moderation_scores(vec![(file_id.to_string(), score)]).await?;
        if self.config.auto_ban != AutoBan::Classifier || self.database.is_file_allowed(file_id).await? {
            return Ok(());
        }
        if band == Band::Sure && self.ban_room().await? > 0 {
            return self.ban_file(file_id, 0.0, BanReason::Classifier).await;
        }
        Ok(self.database.set_hidden(file_id.to_string(), band != Band::Visible).await?)
    }

    pub async fn apply_moderation(&self) -> Result<(), InternalError> {
        let (ban, visible) = self.model.moderation_thresholds();
        let (would_ban, would_hide) = self.database.moderation_band_counts(ban, visible).await?;
        metrics::gauge!("fuzzle_moderation_would_ban").set(would_ban as f64);
        metrics::gauge!("fuzzle_moderation_would_hide").set(would_hide as f64);
        if self.config.auto_ban != AutoBan::Classifier {
            return Ok(self.database.apply_hidden(None).await?);
        }
        if let Some(ban) = ban {
            for file in self.database.ban_candidates(ban, self.ban_room().await?.max(0)).await? {
                self.ban_file(&StickerFileId::from(file), 0.0, BanReason::Classifier).await?;
            }
        }
        metrics::gauge!("fuzzle_moderation_bans_today").set((self.config.auto_ban_cap - self.ban_room().await?) as f64);
        Ok(self.database.apply_hidden(visible).await?)
    }

    pub async fn unban_sticker(&self, sticker_id: &StickerId) -> Result<(), InternalError> {
        let banned = self.database.get_banned_sticker_by_sticker_id(sticker_id).await?.ok_or_else(|| anyhow::anyhow!("sticker {sticker_id} is not banned"))?;
        self.allow_file(&banned.sticker_file_id).await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn allow_file(&self, file_id: &StickerFileId) -> Result<(), InternalError> {
        let sets = self.database.allow_file(file_id, Some(self.config.get_admin_user_id()), self.now()).await?;
        if sets.is_empty() {
            return Ok(());
        }
        if self.store_configured(Store::Server) {
            self.vector_db.delete_banned_stickers(vec![file_id.clone()]).await?;
        }
        let name = file_id.to_string();
        self.edge.index().run((), move |edge| edge.delete(Collection::Banned, &name)).await?;
        for set_id in sets {
            match self.database.removed_set_reason(&set_id).await? {
                Some(BanReason::Automatic) => self.unban_sticker_set(&set_id).await?,
                Some(_) => {}
                None => self.queue_fetch(&set_id, Priority::Person, None, None).await?,
            }
        }
        Ok(())
    }
}
