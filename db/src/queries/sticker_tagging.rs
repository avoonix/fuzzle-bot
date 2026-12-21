use crate::BatchExecute;
use crate::Emoji;
use crate::StickerFileId;
use crate::StickerSetId;
use crate::model::PopularTag;
use crate::sql_query;
use crate::votes::{self, Closure, Votes};
use diesel::dsl::count_star;
use diesel::insert_into;
use diesel::prelude::*;
use diesel::sql_types::BigInt;
use diesel::sql_types::Nullable;
use diesel::sql_types::Text;
use itertools::Itertools;
use std::collections::HashMap;
use telegram::UserId;

use super::DatabaseError;
use super::tag_model;
use crate::PublicRule;

use super::Database;

use super::super::schema::*;

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn vote_on_files(
        &self,
        files: Vec<StickerFileId>,
        add: Vec<String>,
        remove: Vec<String>,
        user: UserId,
    ) -> Result<usize, DatabaseError> {
        let rule = self.rule.clone();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                let mut changed = vec![];
                for file in &files {
                    let before = load_votes(conn, file)?;
                    let model = tag_model::load_model_votes(conn, file, &rule)?;
                    let weights = tag_model::load_weights(conn, &rule)?;
                    let closure = load_closure(conn, before.keys().map(|(tag, _)| tag).chain(&add).chain(&remove).chain(model.keys()))?;
                    let mut after = before.clone();
                    let implied_by_others = |tag: &String| add.iter().any(|other| other != tag && closure.get(other).is_some_and(|implied| implied.contains(tag)));
                    for tag in add.iter().filter(|tag| !implied_by_others(tag)) {
                        votes::vote(&mut after, &model, &weights, &closure, user, rule.min_votes, tag, true);
                    }
                    for tag in &remove {
                        votes::vote(&mut after, &model, &weights, &closure, user, rule.min_votes, tag, false);
                    }
                    if after == before {
                        continue;
                    }
                    changed.push(file.to_string());
                    for (tag, voter) in before.keys().filter(|key| !after.contains_key(key)) {
                        diesel::delete(sticker_file_tag_vote::table.filter(
                            sticker_file_tag_vote::sticker_file_id.eq(file).and(sticker_file_tag_vote::tag.eq(tag)).and(sticker_file_tag_vote::user_id.is(voter)).and(sticker_file_tag_vote::is_model.eq(false)),
                        ))
                        .execute(conn)?;
                    }
                    for ((tag, voter), vote) in after.iter().filter(|(key, vote)| before.get(key) != Some(vote)) {
                        sql_query(
                            "INSERT INTO sticker_file_tag_vote (sticker_file_id, tag, user_id, vote) VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT (sticker_file_id, tag, coalesce(user_id, 0), is_model) DO UPDATE SET vote = excluded.vote, created_at = CURRENT_TIMESTAMP",
                        )
                        .bind::<Text, _>(file)
                        .bind::<Text, _>(tag)
                        .bind::<Nullable<BigInt>, _>(voter)
                        .bind::<BigInt, _>(vote)
                        .execute(conn)?;
                    }
                }
                refresh_public_tags(conn, &changed, &rule)?;
                queue_rescores(conn, &changed, &rule)?;
                QueryResult::Ok(changed.len())
            })
            .map_err(DatabaseError::from)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_own_vote(
        &self,
        file: StickerFileId,
        tag: String,
        user: UserId,
        vote: Option<i64>,
    ) -> Result<(), DatabaseError> {
        let rule = self.rule.clone();
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                diesel::delete(
                    sticker_file_tag_vote::table.filter(
                        sticker_file_tag_vote::sticker_file_id
                            .eq(&file)
                            .and(sticker_file_tag_vote::tag.eq(&tag))
                            .and(sticker_file_tag_vote::user_id.eq(user))
                            .and(sticker_file_tag_vote::is_model.eq(false)),
                    ),
                )
                .execute(conn)?;
                if let Some(vote) = vote {
                    insert_into(sticker_file_tag_vote::table)
                        .values((
                            sticker_file_tag_vote::sticker_file_id.eq(&file),
                            sticker_file_tag_vote::tag.eq(&tag),
                            sticker_file_tag_vote::user_id.eq(user),
                            sticker_file_tag_vote::vote.eq(vote),
                        ))
                        .execute(conn)?;
                }
                let files = [file.to_string()];
                refresh_public_tags(conn, &files, &rule)?;
                queue_rescores(conn, &files, &rule)
            })
            .map_err(DatabaseError::from)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn own_votes(&self, file: StickerFileId, user: UserId) -> Result<HashMap<String, i64>, DatabaseError> {
        self.exec(move |conn| {
            Ok(sticker_file_tag_vote::table
                .filter(
                    sticker_file_tag_vote::sticker_file_id
                        .eq(&file)
                        .and(sticker_file_tag_vote::user_id.eq(user))
                        .and(sticker_file_tag_vote::is_model.eq(false)),
                )
                .select((sticker_file_tag_vote::tag, sticker_file_tag_vote::vote))
                .load(conn)?
                .into_iter()
                .collect())
        })
        .await
    }

    /// except locked stickers
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn vote_on_set(
        &self,
        set_id: &StickerSetId,
        add: Vec<String>,
        remove: Vec<String>,
        user: UserId,
    ) -> Result<usize, DatabaseError> {
        let set_id = set_id.to_string();
        let files = self
            .exec(move |conn| {
                Ok::<_, DatabaseError>(
                    sticker::table
                        .inner_join(sticker_file::table)
                        .filter(sticker::sticker_set_id.eq(set_id))
                        .filter(sticker_file::tags_locked_by_user_id.is_null())
                        .select(sticker::sticker_file_id)
                        .distinct()
                        .load(conn)?,
                )
            })
            .await?;
        self.vote_on_files(files, add, remove, user).await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_user_tag_view(&self, file: &StickerFileId, user: UserId) -> Result<Vec<String>, DatabaseError> {
        let file = file.clone();
        let rule = self.rule.clone();
        self.exec(move |conn| {
            let votes = load_votes(conn, &file)?;
            let model = tag_model::load_model_votes(conn, &file, &rule)?;
            let weights = tag_model::load_weights(conn, &rule)?;
            let closure = load_closure(conn, votes.keys().map(|(tag, _)| tag).chain(model.keys()))?;
            Ok(votes::user_view(&votes, &model, &weights, &closure, user, rule.min_votes)
                .into_iter()
                .collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_sticker_set_tag_counts(
        &self,
        set_id: &StickerSetId,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        let set_id = set_id.to_string();
        self.exec(move |conn| {
            tag_counts(conn, tag_counts_query!("SELECT sticker_file_id FROM sticker WHERE sticker_set_id = ?1"), set_id)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_sticker_set_tag_counts_by_sticker_file_id(
        &self,
        sticker_file_id: &StickerFileId,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        let sticker_file_id = sticker_file_id.to_string();
        self.exec(move |conn| {
            tag_counts(
                conn,
                tag_counts_query!(
                    "SELECT s1.sticker_file_id FROM sticker s1 WHERE s1.sticker_set_id IN (SELECT s2.sticker_set_id FROM sticker s2 WHERE s2.sticker_file_id = ?1)"
                ),
                sticker_file_id,
            )
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_sticker_set_tag_counts_by_owner_id(
        &self,
        owner_id: UserId,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        self.exec(move |conn| {
            tag_counts(
                conn,
                tag_counts_query!(
                    "SELECT sticker_file_id FROM sticker WHERE sticker_set_id IN (SELECT id FROM sticker_set WHERE created_by_user_id = ?1)"
                ),
                owner_id.to_string(),
            )
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_popular_tags(&self, limit: i64, offset: i64) -> Result<Vec<PopularTag>, DatabaseError> {
        self.exec(move |conn| {
            let tags = sticker_file_tag::table
                .group_by(sticker_file_tag::tag)
                .select((sticker_file_tag::tag, count_star()))
                .order(count_star().desc())
                .limit(limit)
                .offset(offset)
                .load(conn)?;

            Ok(tags
                .into_iter()
                .map(|(name, count)| PopularTag { name, count })
                .collect_vec())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_tag_emoji_pairs(&self) -> Result<Vec<(Emoji, String, i64)>, DatabaseError> {
        self.exec(move |conn| {
            let rows: Vec<EmojiTagCount> = sql_query(concat!(
                "SELECT st.emoji AS emoji, t.tag AS tag, count(*) AS count FROM (",
                expanded_tags!(""),
                ") t JOIN sticker st ON st.sticker_file_id = t.sticker_file_id GROUP BY st.emoji, t.tag"
            ))
            .load(conn)?;
            Ok(rows
                .into_iter()
                .map(|row| (Emoji::new_from_string_single(&row.emoji), row.tag, row.count))
                .collect_vec())
        })
        .await
    }
}

pub(super) fn with_implying_tags(conn: &mut SqliteConnection, mut tags: Vec<String>) -> QueryResult<Vec<String>> {
    let implying: Vec<String> = tag_closure::table
        .filter(tag_closure::implied.eq_any(&tags))
        .select(tag_closure::tag)
        .load(conn)?;
    tags.extend(implying);
    Ok(tags)
}

macro_rules! expanded_tags {
    ($filter:expr) => {
        concat!(
            "SELECT DISTINCT s.sticker_file_id AS sticker_file_id, coalesce(c.implied, s.tag) AS tag
             FROM sticker_file_tag s LEFT JOIN tag_closure c ON c.tag = s.tag ",
            $filter
        )
    };
}
pub(super) use expanded_tags;

macro_rules! tag_counts_query {
    ($files:expr) => {
        concat!(
            "SELECT tag, count(*) AS count FROM (",
            expanded_tags!(concat!("WHERE s.sticker_file_id IN (", $files, ")")),
            ") GROUP BY tag ORDER BY count DESC"
        )
    };
}
pub(super) use tag_counts_query;

#[derive(QueryableByName)]
struct TagCount {
    #[diesel(sql_type = Text)]
    tag: String,
    #[diesel(sql_type = BigInt)]
    count: i64,
}

#[derive(QueryableByName)]
struct EmojiTagCount {
    #[diesel(sql_type = Text)]
    emoji: String,
    #[diesel(sql_type = Text)]
    tag: String,
    #[diesel(sql_type = BigInt)]
    count: i64,
}

#[derive(QueryableByName)]
struct TagName {
    #[diesel(sql_type = Text)]
    tag: String,
}

pub(super) fn tag_names(
    conn: &mut SqliteConnection,
    query: &'static str,
    bind: String,
) -> Result<Vec<String>, DatabaseError> {
    Ok(sql_query(query)
        .bind::<Text, _>(bind)
        .load::<TagName>(conn)?
        .into_iter()
        .map(|row| row.tag)
        .collect())
}

pub(super) fn tag_counts(
    conn: &mut SqliteConnection,
    query: &'static str,
    bind: String,
) -> Result<Vec<(String, i64)>, DatabaseError> {
    Ok(sql_query(query)
        .bind::<Text, _>(bind)
        .load::<TagCount>(conn)?
        .into_iter()
        .map(|row| (row.tag, row.count))
        .collect())
}

pub(super) fn load_votes(conn: &mut SqliteConnection, file: &StickerFileId) -> QueryResult<Votes> {
    Ok(sticker_file_tag_vote::table
        .filter(
            sticker_file_tag_vote::sticker_file_id
                .eq(file)
                .and(sticker_file_tag_vote::is_model.eq(false)),
        )
        .select((sticker_file_tag_vote::tag, sticker_file_tag_vote::user_id, sticker_file_tag_vote::vote))
        .load::<(String, Option<UserId>, i64)>(conn)?
        .into_iter()
        .map(|(tag, user, vote)| ((tag, user), vote))
        .collect())
}

pub(super) fn load_closure<'a>(
    conn: &mut SqliteConnection,
    tags: impl Iterator<Item = &'a String>,
) -> QueryResult<Closure> {
    let mut closure = Closure::new();
    for (tag, implied) in tag_closure::table
        .filter(
            tag_closure::tag
                .ne(tag_closure::implied)
                .and(tag_closure::tag.eq_any(tags)),
        )
        .load::<(String, String)>(conn)?
    {
        closure.entry(tag).or_default().insert(implied);
    }
    Ok(closure)
}

pub(super) fn queue_rescores(conn: &mut SqliteConnection, files: &[String], rule: &PublicRule) -> QueryResult<()> {
    rule.rescore_model
        .map_or(Ok(()), |model| super::job::queue_set_rescores(conn, files, model, super::job::Priority::Discovery))
}

pub(super) fn refresh_public_tags(conn: &mut SqliteConnection, files: &[String], rule: &PublicRule) -> QueryResult<()> {
    conn.batch_execute("CREATE TEMP TABLE IF NOT EXISTS public_refresh (id TEXT PRIMARY KEY)")?;
    for file in files {
        sql_query("INSERT OR IGNORE INTO public_refresh (id) VALUES (?1)")
            .bind::<Text, _>(file)
            .execute(conn)?;
    }
    conn.batch_execute("CREATE TEMP TABLE IF NOT EXISTS public_desired (sticker_file_id TEXT NOT NULL, tag TEXT NOT NULL, PRIMARY KEY (sticker_file_id, tag))")?;
    sql_query(
        "WITH voted AS (
             SELECT sticker_file_id, tag FROM sticker_file_tag_vote WHERE sticker_file_id IN (SELECT id FROM public_refresh)
             GROUP BY sticker_file_id, tag
             HAVING total(CASE WHEN NOT is_model THEN vote * coalesce(CASE WHEN ?4 THEN (SELECT vote_weight FROM user u WHERE u.id = user_id) END, 1)
                 WHEN vote > 0 AND ?2 THEN vote WHEN vote < 0 AND ?3 THEN vote ELSE 0 END) >= ?1 - 1e-9
         )
         INSERT OR IGNORE INTO public_desired (sticker_file_id, tag) SELECT sticker_file_id, tag FROM voted",
    )
    .bind::<BigInt, _>(rule.min_votes)
    .bind::<diesel::sql_types::Bool, _>(rule.model_yes)
    .bind::<diesel::sql_types::Bool, _>(rule.model_no)
    .bind::<diesel::sql_types::Bool, _>(rule.weighted)
    .execute(conn)?;
    conn.batch_execute(
        "DELETE FROM sticker_file_tag WHERE sticker_file_id IN (SELECT id FROM public_refresh)
             AND (sticker_file_id, tag) NOT IN (SELECT sticker_file_id, tag FROM public_desired);
         INSERT OR IGNORE INTO sticker_file_tag (sticker_file_id, tag) SELECT sticker_file_id, tag FROM public_desired;
         DELETE FROM public_refresh;
         DELETE FROM public_desired;",
    )?;
    #[cfg(feature = "checks")]
    check_public_tags(conn, files, rule)?;
    Ok(())
}

#[cfg(feature = "checks")]
fn check_public_tags(conn: &mut SqliteConnection, files: &[String], rule: &PublicRule) -> QueryResult<()> {
    let weights = tag_model::load_weights(conn, rule)?;
    for file in files {
        let want = votes::public_direct(
            &load_votes(conn, &StickerFileId::from(file.clone()))?,
            &tag_model::load_model_votes(conn, file, rule)?,
            &weights,
            rule.min_votes,
        );
        let stored: std::collections::BTreeSet<String> = sticker_file_tag::table
            .filter(sticker_file_tag::sticker_file_id.eq(file))
            .select(sticker_file_tag::tag)
            .load(conn)?
            .into_iter()
            .collect();
        assert_eq!(stored, want, "{file}: the stored public tags differ from the votes");
    }
    Ok(())
}
