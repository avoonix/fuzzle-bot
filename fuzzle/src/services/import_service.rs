use env::{Clock, Env, Rng};
use std::{
    collections::{BTreeSet, HashSet},
    pin::pin,
    sync::{Arc, PoisonError},
    time::Duration,
};

use chrono::{NaiveDateTime, TimeDelta};
use itertools::Itertools;
use regex::Regex;
use search::{Collection, models::EmbeddingModel};
use telegram::{PhotoSize, TelegramFileId, UserId};
use tokio::task;
use tracing::Instrument;

use crate::{
    Config,
    bot::{BotError, InternalError, Telegram, UserError},
    classifiers::moderation::Band,
    embedding_models,
    fmetrics::sample,
    inference::Inference,
    services::{EdgeService, ExternalTelegramService, ModelService},
    sticker::{automerge, calculate_sticker_file_hash, fetch_sticker_file},
    util::decode_sticker_set_owner,
};

use db::{
    BanReason, BannedSticker, Database, DatabaseError, Emoji, Job, JobKind, MAX_ATTEMPTS, Priority, StickerFileId,
    StickerId, StickerSetId, StickerType, retry_delay,
};

const BACKFILL_QUEUED: i64 = 1_000;
const TAG_BATCH: i64 = 32;
const EMBEDS_IN_FLIGHT: usize = 7;
const INFERENCES_AT_ONCE: usize = 4;
const VECTOR_WAIT: Duration = Duration::from_secs(8);
const PICTURE_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct ImportService<E: Env> {
    pub(super) env: E,
    pub(super) database: Database,
    pub(super) config: Arc<Config>,
    telegram: Telegram<E>,
    tg_service: ExternalTelegramService<E>,
    inference: Inference<E>,
    pub(super) edge: EdgeService<E>,
    pub(super) model: ModelService<E>,
    embeds: Arc<tokio::sync::Mutex<task::JoinSet<Result<EmbedStep, DatabaseError>>>>,
    taken: Arc<std::sync::Mutex<HashSet<i64>>>,
    inference_turns: Arc<tokio::sync::Semaphore>,
    after_turn: Arc<tokio::sync::Mutex<()>>,
    embedded: Arc<tokio::sync::Notify>,
}

struct Taken(Arc<std::sync::Mutex<HashSet<i64>>>, Vec<i64>);

impl Drop for Taken {
    fn drop(&mut self) {
        let mut taken = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for id in &self.1 {
            taken.remove(id);
        }
    }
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
            tg_service,
            inference,
            edge,
            model,
            embeds: Arc::default(),
            taken: Arc::default(),
            inference_turns: Arc::new(tokio::sync::Semaphore::new(INFERENCES_AT_ONCE)),
            after_turn: Arc::default(),
            embedded: Arc::default(),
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

    async fn queue_embed(
        &self,
        file_id: &StickerFileId,
        model: &'static EmbeddingModel,
        priority: Priority,
        user_id: Option<UserId>,
    ) -> Result<(), DatabaseError> {
        self.database
            .queue_job(JobKind::Embed, file_id.to_string(), model.id, priority, user_id, None, self.now())
            .await
    }

    /// the files that have a similarity vector, after queueing the others and waiting up to 8 s for them
    pub async fn wait_for_vectors(
        &self,
        files: &[StickerFileId],
        priority: Priority,
        user_id: Option<UserId>,
    ) -> Result<Vec<StickerFileId>, InternalError> {
        let names = files.iter().map(ToString::to_string).collect_vec();
        let missing = self
            .embed_and_wait(JobKind::Embed, names, priority, user_id, VECTOR_WAIT)
            .await?;
        Ok(files
            .iter()
            .filter(|file| !missing.contains(&file.to_string()))
            .cloned()
            .collect())
    }

    pub async fn embed_picture(&self, photo: &PhotoSize, user_id: UserId) -> Result<bool, InternalError> {
        let target = format!("{}:{}", photo.file_unique_id, photo.file_id.0);
        let missing = self
            .embed_and_wait(JobKind::EmbedPicture, vec![target], Priority::Person, Some(user_id), PICTURE_WAIT)
            .await?;
        Ok(missing.is_empty())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn embed_and_wait(
        &self,
        kind: JobKind,
        targets: Vec<String>,
        priority: Priority,
        user_id: Option<UserId>,
        timeout: Duration,
    ) -> Result<Vec<String>, InternalError> {
        let mut missing = self.edge.without_vector(kind, targets).await?;
        if missing.is_empty() || !self.inference.is_configured() {
            return Ok(missing);
        }
        for target in &missing {
            self.database
                .queue_job(kind, target.clone(), embedding_models::SIMILARITY.id, priority, user_id, None, self.now())
                .await?;
        }
        let mut deadline = pin!(self.env.clock().sleep(timeout));
        loop {
            let mut embedded = pin!(self.embedded.notified());
            embedded.as_mut().enable();
            missing = self.edge.without_vector(kind, missing).await?;
            if missing.is_empty() {
                return Ok(missing);
            }
            tokio::select! {
                biased;
                () = embedded => {}
                () = &mut deadline => return Ok(missing),
            }
        }
    }

    async fn queue_embeds(
        &self,
        file_id: &StickerFileId,
        priority: Priority,
        user_id: Option<UserId>,
    ) -> Result<(), DatabaseError> {
        for model in embedding_models::edge_models() {
            self.queue_embed(file_id, model, priority, user_id).await?;
        }
        Ok(())
    }

    async fn queue_banned_embeds(&self, sticker_id: &StickerId, priority: Priority) -> Result<(), DatabaseError> {
        for model in embedding_models::edge_models() {
            self.database
                .queue_job(JobKind::EmbedBanned, sticker_id.to_string(), model.id, priority, None, None, self.now())
                .await?;
        }
        Ok(())
    }

    async fn missing_vectors(
        &self,
        model: &'static EmbeddingModel,
        files: Vec<StickerFileId>,
    ) -> Result<Vec<StickerFileId>, InternalError> {
        Ok(self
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
            .await?)
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn refetch_if_stale(&self, set_id: &StickerSetId, user_id: Option<UserId>) -> Result<(), DatabaseError> {
        let last_fetched = self
            .database
            .get_sticker_set_by_id(set_id)
            .await?
            .and_then(|set| set.last_fetched);
        if last_fetched.is_none_or(|last| self.now() - last >= TimeDelta::days(1)) {
            self.queue_fetch(set_id, Priority::Person, user_id, None).await?;
        }
        Ok(())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn schedule_step(&self) -> Result<usize, InternalError> {
        let queued = self.database.queue_due_refetches(self.now()).await?;
        self.database
            .delete_backfills_except(embedding_models::edge_models().map(|model| model.id).collect())
            .await?;
        if self.edge.index().is_configured() {
            for model in embedding_models::edge_models() {
                self.database
                    .backfill_step(model.id, BACKFILL_QUEUED, self.now())
                    .await?;
                self.queue_tag_embeds(model).await?;
            }
            self.database
                .dedupe_pass_step(embedding_models::DUPLICATES.id, BACKFILL_QUEUED, self.now())
                .await?;
        }
        let counts = self.database.count_waiting_jobs().await?;
        for kind in JobKind::ALL {
            let name = kind.label();
            for priority in 1..=4 {
                let count = counts
                    .iter()
                    .find(|c| c.0 == kind as i64 && c.1 == priority)
                    .map_or(0, |c| c.2);
                metrics::gauge!("fuzzle_jobs_waiting", "kind" => name, "priority" => priority.to_string())
                    .set(count as f64);
            }
        }
        let (waiting, oldest) = self.database.count_waiting_updates().await?;
        metrics::gauge!("fuzzle_updates_waiting").set(waiting as f64);
        metrics::gauge!("fuzzle_update_oldest_wait_seconds")
            .set(oldest.map_or(0.0, |at| (self.now() - at).as_seconds_f64()));
        Ok(queued)
    }

    pub async fn fetch_step(&self) -> Result<bool, DatabaseError> {
        let now = self.now();
        let Some(job) = self.database.next_job(&[JobKind::Fetch], &[""], &[], now).await? else {
            return Ok(false);
        };
        let span = tracing::info_span!("fetch_job", set_id = job.target, priority = ?job.priority, custom.keep_trace = sample(0.01));
        match self.fetch_set(&job).instrument(span).await {
            Ok(()) => self.database.delete_job(job.id).await?,
            Err(error)
                if self
                    .database
                    .is_sticker_set_banned(&StickerSetId::from(&job.target))
                    .await? =>
            {
                tracing::info!(set_id = job.target, %error, "set banned during its fetch");
                self.database.delete_job(job.id).await?;
            }
            Err(error) => self.retry_or_drop(&job, JobKind::Fetch, &error, now).await?,
        }
        Ok(true)
    }

    pub async fn restart_dedupe_pass(&self) -> Result<i64, DatabaseError> {
        self.database.restart_dedupe_pass().await
    }

    pub async fn dedupe_step(&self) -> Result<bool, InternalError> {
        let now = self.now();
        let model = &embedding_models::DUPLICATES;
        if !self.edge.index().blocking(false, |edge| Ok(edge.similar_ready()))? {
            return Ok(false);
        }
        let Some(job) = self
            .database
            .next_job(&[JobKind::Dedupe], &[model.id], &[], now)
            .await?
        else {
            return Ok(false);
        };
        let span = tracing::info_span!("dedupe_job", target = job.target, priority = ?job.priority, custom.keep_trace = sample(0.01));
        match self.dedupe_file(&job.target, model).instrument(span).await {
            Ok(false) => return Ok(false),
            Ok(true) => self.database.delete_job(job.id).await?,
            Err(InternalError::NotFound(what)) => {
                tracing::warn!("{what} not found");
                self.database.delete_job(job.id).await?;
            }
            Err(error) => self.retry_or_drop(&job, JobKind::Dedupe, &error, now).await?,
        }
        Ok(true)
    }

    async fn dedupe_file(&self, target: &str, model: &'static EmbeddingModel) -> Result<bool, InternalError> {
        let file_id = StickerFileId::from(target.to_owned());
        let Some(sticker) = self.database.get_some_sticker_by_file_id(&file_id).await? else {
            return Ok(true);
        };
        let names = vec![target.to_owned()];
        let Some((_, vector)) = self
            .edge
            .index()
            .run(vec![], move |edge| edge.vectors(Collection::Stickers, model, &names))
            .await?
            .pop()
        else {
            return Ok(true);
        };
        automerge(&sticker.id, vector, self.database.clone(), self.edge.index(), &self.telegram).await
    }

    pub async fn embed_step(&self) -> Result<EmbedStep, DatabaseError> {
        let mut tasks = self.embeds.lock().await;
        let now = self.now();
        let models = if self.edge.index().is_configured() {
            embedding_models::edge_models().map(|model| model.id).collect_vec()
        } else {
            vec![]
        };
        while tasks.len() < EMBEDS_IN_FLIGHT {
            let skip = self
                .taken
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .copied()
                .collect_vec();
            let Some(job) = self
                .database
                .next_job(
                    &[
                        JobKind::Embed,
                        JobKind::EmbedBanned,
                        JobKind::EmbedTag,
                        JobKind::RescoreSet,
                        JobKind::EmbedPicture,
                    ],
                    &models,
                    &skip,
                    now,
                )
                .await?
            else {
                break;
            };
            let batch = if job.kind == JobKind::EmbedTag {
                self.database.due_jobs_like(&job, &skip, now, TAG_BATCH - 1).await?
            } else {
                vec![]
            };
            let ids = std::iter::once(job.id)
                .chain(batch.iter().map(|(id, _)| *id))
                .collect_vec();
            self.taken.lock().unwrap_or_else(PoisonError::into_inner).extend(&ids);
            let (taken, this) = (Taken(self.taken.clone(), ids), self.clone());
            tasks.spawn(async move {
                let _taken = taken;
                this.embed_job(job, batch, now).await
            });
        }
        let ended = |result: Result<_, task::JoinError>| {
            result.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
        };
        let Some(first) = tasks.join_next().await else {
            return Ok(EmbedStep::Idle);
        };
        if ended(first)? != EmbedStep::Waiting {
            return Ok(EmbedStep::Ran);
        }
        while let Some(other) = tasks.join_next().await {
            ended(other)?;
        }
        Ok(EmbedStep::Waiting)
    }

    async fn embed_job(
        &self,
        job: Job,
        batch: Vec<(i64, String)>,
        now: NaiveDateTime,
    ) -> Result<EmbedStep, DatabaseError> {
        let Some(model) = embedding_models::by_id(&job.model) else {
            self.database.delete_job(job.id).await?;
            return Ok(EmbedStep::Ran);
        };
        let span = tracing::info_span!("embed_job", target = job.target, model = model.id, priority = ?job.priority, custom.keep_trace = sample(0.01));
        let work = async {
            match job.kind {
                JobKind::EmbedBanned => self.embed_banned(&job.target, model).await,
                JobKind::EmbedTag => self.embed_tags(batch, &job, model).await,
                JobKind::RescoreSet => self.rescore_set(&job.target).await,
                JobKind::EmbedPicture => self.embed_picture_job(&job.target, model).await,
                _ => self.embed_file(&job.target, model, job.priority).await,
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

    async fn retry_or_drop(
        &self,
        job: &Job,
        kind: JobKind,
        error: &InternalError,
        now: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        let attempts = job.attempts + 1;
        if attempts < MAX_ATTEMPTS {
            tracing::warn!(?kind, target = job.target, attempts, %error, "job failed, retrying later");
            return self
                .database
                .retry_job(job.id, attempts, now + retry_delay(attempts))
                .await;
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
            self.database
                .delete_sticker_set(&StickerSetId::from(&job.target))
                .await?;
        }
        let changed = self.save_set(&set, job).await?;
        if changed {
            self.database
                .queue_job(
                    JobKind::RescoreSet,
                    set.name.clone(),
                    embedding_models::SIGLIP2_SO400M.id,
                    Priority::Maintenance,
                    None,
                    None,
                    self.now(),
                )
                .await?;
        }
        self.database.set_fetched(set.name, changed, self.now()).await?;
        Ok(())
    }

    /// true if changed
    async fn save_set(&self, set: &telegram::StickerSet, job: &Job) -> Result<bool, InternalError> {
        let set_id = StickerSetId::from(&set.name);
        let before = self.database.get_sticker_set_by_id(&set_id).await?;
        let mut changed = before
            .as_ref()
            .is_none_or(|before| before.title.as_deref() != Some(&set.title));

        self.database
            .upsert_sticker_set_with_title(&set_id, &set.title, job.user_id)
            .await?;
        self.database
            .set_sticker_count(set_id.to_string(), i64::try_from(set.stickers.len())?)
            .await?;

        if self
            .database
            .get_sticker_set_by_id(&set_id)
            .await?
            .is_some_and(|set| set.telegram_pack_id.is_none())
        {
            let numeric_set_id = match job.telegram_pack_id {
                Some(id) => Some(id),
                None => self
                    .tg_service
                    .get_sticker_pack_id(set.name.clone())
                    .await
                    .map(|r| r.telegram_pack_id),
            };
            if let Some(telegram_pack_id) = numeric_set_id {
                let creator_id = decode_sticker_set_owner(telegram_pack_id)?;
                self.database
                    .upsert_sticker_set_with_creator(&set_id, creator_id, job.user_id)
                    .await?;
                self.database.set_telegram_pack_id(&set_id, telegram_pack_id).await?;
            }
        }

        let saved_stickers = self.database.get_all_stickers_in_set(&set_id).await?;

        let re = Regex::new(r"(\W|^)@([_a-zA-Z0-9]+)\b").expect("static regex to compile");
        for (_, [_, username]) in re.captures_iter(&set.title).map(|c| c.extract()) {
            self.database.add_username(username).await?;
        }

        let mut new = set
            .stickers
            .iter()
            .filter(|s| saved_stickers.iter().all(|saved| *saved.id != s.file_unique_id))
            .collect_vec();
        for i in (1..new.len()).rev() {
            new.swap(i, usize::try_from(self.env.rng().next_u64() % (i as u64 + 1)).expect("below i + 1"));
        }
        let (sample, rest) = match job.priority {
            Priority::Person => (Priority::New, Priority::New),
            Priority::New => (Priority::Maintenance, Priority::Backfill),
            other => (other, other),
        };
        let mut sampled = i64::try_from(saved_stickers.len())?;
        for sticker in new {
            if self
                .database
                .is_sticker_banned(&StickerId::from(&sticker.file_unique_id))
                .await?
            {
                continue;
            }
            changed = true;
            let in_sample = sampled < self.config.set_early_ban_min_scored;
            let priority = if in_sample { sample } else { rest };
            sampled += i64::from(self.import_new_sticker(sticker, &set_id, priority, job.user_id).await?);
        }
        for saved in &saved_stickers {
            let Some(s) = set.stickers.iter().find(|s| s.file_unique_id == *saved.id) else {
                continue;
            };
            let emoji = s.emoji.as_ref().map(Emoji::new_from_string_single);
            if emoji != saved.emoji {
                changed = true;
            }
            if s.file_id != saved.telegram_file_identifier || emoji != saved.emoji {
                self.database
                    .update_sticker(saved.id.clone(), s.file_id.clone(), emoji)
                    .await?;
                self.database
                    .set_file_unavailable(saved.sticker_file_id.to_string(), false)
                    .await?;
            }
            let files = self
                .database
                .get_sticker_files_by_ids(std::slice::from_ref(&saved.sticker_file_id))
                .await?;
            match files.first() {
                Some(file) if file.thumbnail_file_id.is_some() || s.thumbnail.is_none() => {}
                Some(_) => {
                    tracing::info!(set_id = %saved.sticker_set_id, "found previously non-imported thumbnail");
                    self.import_new_sticker(s, &set_id, rest, job.user_id).await?;
                }
                None => _ = self.import_new_sticker(s, &set_id, rest, job.user_id).await?,
            }
        }

        for sticker in saved_stickers
            .iter()
            .filter(|s| !set.stickers.iter().any(|s2| s2.file_unique_id == *s.id))
        {
            changed = true;
            self.database.delete_sticker(&sticker.id).await?; // only deletes the sticker, not the file
        }

        let mut files = vec![];
        for sticker in &saved_stickers {
            if !self
                .database
                .is_file_unavailable(sticker.sticker_file_id.to_string())
                .await?
            {
                files.push(sticker.sticker_file_id.clone());
            }
        }
        for model in embedding_models::edge_models() {
            if !self.database.backfill_done(model.id).await? {
                continue;
            }
            match self.missing_vectors(model, files.clone()).await {
                Ok(missing) => {
                    for file_id in missing {
                        self.queue_embed(&file_id, model, rest, job.user_id).await?;
                    }
                }
                Err(error) => tracing::warn!(%error, model = model.id, "skipping the check for files without a vector"),
            }
        }

        self.possibly_auto_ban_set(&set_id).await?;
        Ok(changed)
    }

    async fn import_new_sticker(
        &self,
        sticker: &telegram::Sticker,
        set_id: &StickerSetId,
        priority: Priority,
        user_id: Option<UserId>,
    ) -> Result<bool, InternalError> {
        match self.save_sticker(sticker, set_id).await {
            Ok(file_id) => {
                self.queue_embeds(&file_id, priority, user_id).await?;
                return Ok(true);
            }
            Err(InternalError::Telegram(e)) if e.is_wrong_file_id() => {
                tracing::warn!("invalid file_id for a sticker, continuing")
            }
            Err(InternalError::Database(DatabaseError::TryingToInsertRemovedSticker)) => {
                tracing::info!("trying to insert removed sticker")
            }
            Err(other) => return Err(other),
        }
        Ok(false)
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
            return Err(UserError::StickerSetBanned.into());
        }

        // sticker is not in database; ensure that the set exists before inserting the sticker
        self.database
            .upsert_sticker_set(&set_id, Some(added_by_user_id))
            .await?;
        tracing::info!("sticker not in database");

        if self.database.is_sticker_banned(&sticker_id).await? {
            return Err(UserError::StickerBanned.into());
        }

        let file_id = match self.save_sticker(&sticker, &set_id).await {
            Err(InternalError::Database(DatabaseError::TryingToInsertRemovedSticker)) => {
                return Err(UserError::StickerBanned.into());
            }
            other => other?,
        };
        self.queue_embeds(&file_id, Priority::Person, Some(added_by_user_id))
            .await?;
        self.queue_fetch(&set_id, Priority::Person, Some(added_by_user_id), None)
            .await?;
        Ok(())
    }

    #[tracing::instrument(skip(self, sticker))]
    async fn save_sticker(
        &self,
        sticker: &telegram::Sticker,
        set_name: &StickerSetId,
    ) -> Result<StickerFileId, InternalError> {
        let emoji = sticker.emoji.as_ref().map(Emoji::new_from_string_single);

        let (buf, _) = fetch_sticker_file(sticker.file_id.clone(), &self.telegram).await?;
        let thread_span = tracing::info_span!("spawn_blocking_calculate_sticker_file_hash").or_current();
        let file_hash = env::blocking(move || thread_span.in_scope(|| calculate_sticker_file_hash(buf))).await??;

        let canonical_file_hash = self.database.find_canonical_sticker_file_id(&file_hash).await?;
        if let Some(banned) = self
            .database
            .get_banned_sticker_by_sticker_file_id(&canonical_file_hash)
            .await?
        {
            let copy = BannedSticker {
                id: StickerId::from(&sticker.file_unique_id),
                sticker_set_id: set_name.clone(),
                telegram_file_identifier: sticker.file_id.clone(),
                thumbnail_file_id: sticker.thumbnail.as_ref().map(|t| t.file_id.clone()),
                ..banned
            };
            let id = copy.id.clone();
            self.database.add_banned_sticker(copy).await?;
            self.queue_banned_embeds(&id, Priority::Backfill).await?;
            return Err(DatabaseError::TryingToInsertRemovedSticker.into());
        }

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

    async fn inference_turn(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.inference_turns
            .acquire()
            .instrument(tracing::info_span!("wait_inference_turn"))
            .await
            .expect("the semaphore is never closed")
    }

    async fn rescore_set(&self, set: &str) -> Result<(), InternalError> {
        let files = self
            .database
            .get_all_stickers_in_set(&StickerSetId::from(set))
            .await?
            .into_iter()
            .map(|sticker| sticker.sticker_file_id.to_string())
            .unique()
            .collect();
        self.model.rescore(files).await
    }

    pub(super) async fn embed_file(
        &self,
        target: &str,
        model: &'static EmbeddingModel,
        priority: Priority,
    ) -> Result<(), InternalError> {
        let file_id = StickerFileId::from(target.to_owned());
        let Some(file) = self
            .database
            .get_sticker_files_by_ids(std::slice::from_ref(&file_id))
            .await?
            .pop()
        else {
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
        let Some(buf) = self.pixels_for_embedding(source, model).await? else {
            tracing::warn!(%file_id, "file unavailable, waiting for a new file id from the next refetch");
            return Ok(self.database.set_file_unavailable(file_id.to_string(), true).await?);
        };
        let turn = self.inference_turn().await;

        if !self
            .edge
            .index()
            .run(true, {
                let file_id = file_id.to_string();
                move |edge| edge.exists_by_name(Collection::Stickers, &file_id)
            })
            .await?
        {
            self.edge.write_points(vec![file_id.to_string()]).await?;
        }
        let vector = self.inference.image(model, buf.into()).await?;
        drop(turn);
        let _after = self
            .after_turn
            .lock()
            .instrument(tracing::info_span!("wait_after_turn"))
            .await;
        let score = (model.id == embedding_models::SIGLIP2_SO400M.id)
            .then(|| self.model.moderation_score(&vector))
            .flatten();
        let vectors = vec![(model.id, vector.clone())];
        let name = file_id.to_string();
        self.edge
            .index()
            .run((), move |edge| edge.write_vectors(Collection::Stickers, &name, vectors))
            .await?;
        self.embedded.notify_waiters();
        if model.id == embedding_models::SIGLIP2_SO400M.id {
            self.database
                .queue_set_rescores(vec![file_id.to_string()], model.id, priority)
                .await?;
        }
        let scored = score.is_some();
        if let Some((score, hide, band)) = score {
            self.moderate_new(&file_id, score, hide, band).await?;
        }
        if model.id == embedding_models::DUPLICATES.id && file.sticker_type == StickerType::Static {
            match automerge(&sticker.id, vector, self.database.clone(), self.edge.index(), &self.telegram).await {
                Err(InternalError::NotFound(what)) => tracing::warn!("{what} not found"),
                Ok(false) => {
                    self.database
                        .queue_job(
                            JobKind::Dedupe,
                            file_id.to_string(),
                            model.id,
                            Priority::Backfill,
                            None,
                            None,
                            self.now(),
                        )
                        .await?;
                }
                other => _ = other?,
            }
        }
        if scored {
            self.possibly_auto_ban_set(&sticker.sticker_set_id).await?;
        }
        Ok(())
    }

    async fn embed_picture_job(&self, target: &str, model: &'static EmbeddingModel) -> Result<(), InternalError> {
        let Some((picture_id, file_id)) = target.split_once(':') else {
            return Ok(());
        };
        let source = Some(TelegramFileId(file_id.to_owned()));
        let Some(buf) = self.pixels_for_embedding(source, model).await? else {
            return Ok(());
        };
        let turn = self.inference_turn().await;
        let vector = self.inference.image(model, buf.into()).await?;
        drop(turn);
        self.edge.add_picture_vector(picture_id.to_owned(), vector);
        self.embedded.notify_waiters();
        Ok(())
    }

    pub(super) async fn embed_banned(&self, target: &str, model: &'static EmbeddingModel) -> Result<(), InternalError> {
        let Some(banned) = self
            .database
            .get_banned_sticker_by_sticker_id(&StickerId::from(target))
            .await?
        else {
            return Ok(());
        };
        let name = banned.sticker_file_id.to_string();
        if self.has_banned_vector(name.clone(), model).await? || self.copy_to_banned(name.clone(), model).await? {
            return Ok(());
        }
        let source = if banned.sticker_type == StickerType::Static {
            Some(banned.telegram_file_identifier)
        } else {
            banned.thumbnail_file_id
        };
        let Some(buf) = self.pixels_for_embedding(source, model).await? else {
            tracing::warn!(sticker_id = target, "banned sticker's file unavailable");
            return Ok(self.database.set_banned_file_unavailable(target.to_owned()).await?);
        };
        let _turn = self.inference_turn().await;
        if self.has_banned_vector(name.clone(), model).await? {
            return Ok(());
        }
        let vector = self.inference.image(model, buf.into()).await?;
        self.edge
            .index()
            .run((), move |edge| edge.write_vectors(Collection::Banned, &name, vec![(model.id, vector)]))
            .await?;
        Ok(())
    }

    async fn has_banned_vector(&self, name: String, model: &'static EmbeddingModel) -> Result<bool, InternalError> {
        Ok(self
            .edge
            .index()
            .run(true, move |edge| edge.has_vector(Collection::Banned, &name, model))
            .await?)
    }

    async fn copy_to_banned(&self, name: String, model: &'static EmbeddingModel) -> Result<bool, InternalError> {
        Ok(self
            .edge
            .index()
            .run(false, move |edge| {
                let Some((_, vector)) = edge
                    .vectors(Collection::Stickers, model, std::slice::from_ref(&name))?
                    .pop()
                else {
                    return Ok(false);
                };
                edge.write_vectors(Collection::Banned, &name, vec![(model.id, vector)])?;
                Ok(true)
            })
            .await?)
    }

    async fn queue_tag_embeds(&self, model: &'static EmbeddingModel) -> Result<(), InternalError> {
        let names: BTreeSet<String> = self.database.tag_and_alias_names(None).await?.into_iter().collect();
        let (with_vector, points) = self
            .edge
            .index()
            .run(Default::default(), move |edge| {
                Ok((edge.names(Collection::Tags, Some(model))?, edge.names(Collection::Tags, None)?))
            })
            .await?;
        let gone = points
            .into_iter()
            .filter(|name| !names.contains(name))
            .sorted()
            .collect_vec();
        self.edge
            .index()
            .run((), move |edge| gone.iter().try_for_each(|name| edge.delete(Collection::Tags, name)))
            .await?;
        let waiting: HashSet<String> = self
            .database
            .waiting_targets(JobKind::EmbedTag, model.id)
            .await?
            .into_iter()
            .collect();
        let missing = names
            .into_iter()
            .filter(|name| !with_vector.contains(name) && !waiting.contains(name))
            .collect_vec();
        Ok(self
            .database
            .queue_jobs(JobKind::EmbedTag, missing, model.id, Priority::Maintenance, self.now())
            .await?)
    }

    async fn embed_tags(
        &self,
        others: Vec<(i64, String)>,
        job: &Job,
        model: &'static EmbeddingModel,
    ) -> Result<(), InternalError> {
        let _turn = self.inference_turn().await;
        let batch = std::iter::once(job.target.clone())
            .chain(others.iter().map(|(_, name)| name.clone()))
            .collect_vec();
        let names = self.database.tag_and_alias_names(Some(batch)).await?;
        if !names.is_empty() {
            let vectors = self.inference.texts(model, &names).await?;
            self.edge
                .index()
                .run((), move |edge| {
                    names.iter().zip(vectors).try_for_each(|(name, vector)| {
                        edge.write_vectors(Collection::Tags, name, vec![(model.id, vector)])
                    })
                })
                .await?;
        }
        for (id, _) in others {
            self.database.delete_job(id).await?;
        }
        Ok(())
    }

    async fn pixels_for_embedding(
        &self,
        source: Option<TelegramFileId>,
        model: &'static EmbeddingModel,
    ) -> Result<Option<Vec<u8>>, InternalError> {
        let Some(source) = source else { return Ok(None) };
        let file = match fetch_sticker_file(source, &self.telegram).await {
            Err(InternalError::Telegram(e)) if e.is_wrong_file_id() => return Ok(None),
            result => result?.0,
        };
        let thread_span = tracing::info_span!("spawn_blocking_pixels").or_current();
        Ok(Some(env::blocking(move || thread_span.in_scope(|| search::inference::pixels(model, &file))).await??))
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn possibly_auto_ban_set(&self, sticker_set_id: &StickerSetId) -> Result<bool, InternalError> {
        if self.database.is_sticker_set_banned(sticker_set_id).await? {
            return Ok(false);
        }
        let banned = self
            .database
            .get_banned_sticker_count_for_set_id(sticker_set_id)
            .await?;
        let live = self
            .database
            .live_sticker_count_for_set_id(sticker_set_id.to_string())
            .await?;
        let size = self
            .database
            .sticker_count_for_set_id(sticker_set_id.to_string())
            .await?
            .unwrap_or(0)
            .max(banned + live);
        let over_share = |count: i64| count as f64 > size as f64 * self.config.set_ban_share;
        let doubted = match self.model.moderation_thresholds().1 {
            Some(visible) => self
                .database
                .doubted_per_set(visible, Some(sticker_set_id.to_string()))
                .await?
                .first()
                .map_or(0, |(_, count)| *count),
            None => 0,
        };
        let rule = if over_share(banned) {
            "half"
        } else if over_share(banned + doubted) {
            "half_hidden"
        } else {
            let (scored_live, allowed) = self
                .database
                .scored_and_allowed_for_set_id(sticker_set_id.to_string())
                .await?;
            let scored = banned + scored_live;
            if allowed
                || scored < self.config.set_early_ban_min_scored
                || (banned as f64 / scored as f64) < self.config.set_early_ban_share
            {
                return Ok(false);
            }
            "early"
        };
        metrics::counter!("fuzzle_set_bans_total", "rule" => rule).increment(1);
        self.ban_sticker_set(sticker_set_id, BanReason::Automatic).await?;
        Ok(true)
    }

    /// ban set and record who is to blame for adding it
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_sticker_set(&self, set_id: &StickerSetId, reason: BanReason) -> Result<(), DatabaseError> {
        let set = self.database.get_sticker_set_by_id(set_id).await?;
        self.database.delete_sticker_set(set_id).await?;
        self.database
            .ban_set(set_id, set.and_then(|set| set.added_by_user_id), reason, self.now())
            .await?;
        Ok(())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn unban_sticker_set(&self, set_id: &StickerSetId) -> Result<(), DatabaseError> {
        let original_adder = self.database.unban_set(set_id).await?;
        self.database.upsert_sticker_set(set_id, original_adder).await?;
        self.queue_fetch(set_id, Priority::Person, original_adder, None).await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_sticker(&self, sticker_id: &StickerId, ban_reason: BanReason) -> Result<(), InternalError> {
        let sticker = self
            .database
            .get_sticker_by_id(sticker_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("sticker {sticker_id} not found"))?;
        self.ban_file(&sticker.sticker_file_id, ban_reason).await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn ban_file(&self, file_id: &StickerFileId, ban_reason: BanReason) -> Result<(), InternalError> {
        if self.database.get_some_sticker_by_file_id(file_id).await?.is_none() {
            return Ok(());
        }
        let banned = self.database.ban_file(file_id, ban_reason, self.now()).await?;
        for (sticker_id, _) in &banned {
            self.queue_banned_embeds(sticker_id, Priority::Person).await?;
        }
        for model in embedding_models::edge_models() {
            if !banned.is_empty()
                && let Err(error) = self.copy_to_banned(file_id.to_string(), model).await
            {
                tracing::warn!(%file_id, %error, "copying the vector of a banned file failed, its embed job will do it");
            }
        }
        let sets: Vec<StickerSetId> = banned.into_iter().map(|(_, set_id)| set_id).unique().collect();
        for set_id in &sets {
            self.possibly_auto_ban_set(set_id).await?;
        }
        Ok(())
    }

    async fn moderate_new(
        &self,
        file_id: &StickerFileId,
        score: f32,
        hide: f32,
        band: Band,
    ) -> Result<(), InternalError> {
        self.database
            .set_moderation_scores(vec![(file_id.to_string(), score, hide)])
            .await?;
        if self.database.is_file_protected(file_id).await? {
            return Ok(());
        }
        if band == Band::Sure {
            return self.ban_file(file_id, BanReason::Classifier).await;
        }
        Ok(self
            .database
            .set_hidden(file_id.to_string(), band != Band::Visible)
            .await?)
    }

    pub async fn apply_moderation(&self) -> Result<(), InternalError> {
        let ((ban, visible), hide) = (self.model.moderation_thresholds(), self.model.hide_threshold());
        let (would_ban, would_hide) = self.database.moderation_band_counts(ban, visible, hide).await?;
        metrics::gauge!("fuzzle_moderation_would_ban").set(would_ban as f64);
        metrics::gauge!("fuzzle_moderation_would_hide").set(would_hide as f64);
        let [shadow_ban, shadow_visible, shadow_hide] = self.model.shadow_thresholds();
        let (would_ban, would_hide) = self
            .database
            .moderation_band_counts(shadow_ban, shadow_visible, shadow_hide)
            .await?;
        metrics::gauge!("fuzzle_moderation_shadow_would_ban").set(would_ban as f64);
        metrics::gauge!("fuzzle_moderation_shadow_would_hide").set(would_hide as f64);
        for (rule, [ban, hide]) in [("active", [ban, hide]), ("shadow", [shadow_ban, shadow_hide])] {
            metrics::gauge!("fuzzle_moderation_judged", "rule" => rule, "side" => "ban")
                .set(f64::from(u8::from(ban.is_some())));
            metrics::gauge!("fuzzle_moderation_judged", "rule" => rule, "side" => "hide")
                .set(f64::from(u8::from(hide.is_some())));
        }
        if let Some(model) = self.model.moderation_model() {
            let (bad, hide) = match (self.config.moderation_live_share, model.meta.shadow) {
                (true, _) => (model.meta.bad_share, model.meta.hide_share),
                (false, Some(shadow)) => (shadow.bad_share, shadow.hide_share),
                (false, None) => (None, None),
            };
            for (side, share) in [("bad", bad), ("hide", hide)] {
                metrics::gauge!("fuzzle_moderation_live_share", "side" => side).set(share.unwrap_or(f64::NAN));
            }
        }
        if let Some(ban) = ban {
            for file in self.database.ban_candidates(ban).await? {
                self.ban_file(&StickerFileId::from(file), BanReason::Classifier).await?;
            }
        }
        let today = self.now().date().and_time(chrono::NaiveTime::MIN);
        metrics::gauge!("fuzzle_moderation_bans_today").set(self.database.classifier_bans_since(today).await? as f64);
        self.database.apply_hidden(visible, hide).await?;
        if let Some(visible) = visible {
            for (set_id, _) in self.database.doubted_per_set(visible, None).await? {
                self.possibly_auto_ban_set(&StickerSetId::from(set_id)).await?;
            }
        }
        Ok(())
    }

    pub async fn unban_sticker(&self, sticker_id: &StickerId) -> Result<(), InternalError> {
        let banned = self
            .database
            .get_banned_sticker_by_sticker_id(sticker_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("sticker {sticker_id} is not banned"))?;
        self.allow_file(&banned.sticker_file_id).await
    }

    pub async fn allow_file(&self, file_id: &StickerFileId) -> Result<(), InternalError> {
        self.rescue_file(file_id, false).await
    }

    pub async fn hide_file(&self, file_id: &StickerFileId) -> Result<(), InternalError> {
        self.rescue_file(file_id, true).await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    async fn rescue_file(&self, file_id: &StickerFileId, hide: bool) -> Result<(), InternalError> {
        let sets = self
            .database
            .allow_file(file_id, Some(self.config.get_admin_user_id()), self.now(), hide)
            .await?;
        if sets.is_empty() {
            return Ok(());
        }
        let name = file_id.to_string();
        self.edge
            .index()
            .run((), move |edge| edge.delete(Collection::Banned, &name))
            .await?;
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
