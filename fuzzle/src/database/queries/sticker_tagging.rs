use diesel::delete;
use diesel::dsl::count_star;
use diesel::dsl::exists;
use diesel::dsl::not;
use diesel::dsl::sql;
use diesel::insert_into;
use diesel::prelude::*;
use diesel::sql_query;
use diesel::sql_types::BigInt;
use diesel::sql_types::Text;
use itertools::Itertools;
use std::collections::HashMap;

use crate::database::model::PopularTag;
use crate::database::UserStats;
use crate::util::Emoji;
use crate::util::StickerFileId;
use crate::util::StickerSetId;
use crate::tags::votes::{self, Closure, Votes};
use diesel::connection::SimpleConnection;
use diesel::sql_types::Nullable;

use super::sticker::max;
use super::DatabaseError;

use super::Database;

use super::super::schema::*;

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn vote_on_files(
        &self,
        files: Vec<StickerFileId>,
        add: Vec<String>,
        remove: Vec<String>,
        user: i64,
    ) -> Result<usize, DatabaseError> {
        let min_votes = self.public_tag_min_votes;
        self.exec(move |conn| {
            conn.immediate_transaction(|conn| {
                let mut changed = vec![];
                for file in &files {
                    let before = load_votes(conn, file)?;
                    let closure = load_closure(conn, before.keys().map(|(tag, _)| tag).chain(&add).chain(&remove))?;
                    let mut after = before.clone();
                    let implied_by_others = |tag: &String| add.iter().any(|other| other != tag && closure.get(other).is_some_and(|implied| implied.contains(tag)));
                    for tag in add.iter().filter(|tag| !implied_by_others(tag)) {
                        votes::vote(&mut after, &closure, user, min_votes, tag, true);
                    }
                    for tag in &remove {
                        votes::vote(&mut after, &closure, user, min_votes, tag, false);
                    }
                    if after == before {
                        continue;
                    }
                    changed.push(file.to_string());
                    for (tag, voter) in before.keys().filter(|key| !after.contains_key(key)) {
                        sql_query("DELETE FROM sticker_file_tag_vote WHERE sticker_file_id = ?1 AND tag = ?2 AND user_id IS ?3")
                            .bind::<Text, _>(file)
                            .bind::<Text, _>(tag)
                            .bind::<Nullable<BigInt>, _>(voter)
                            .execute(conn)?;
                    }
                    for ((tag, voter), vote) in after.iter().filter(|(key, vote)| before.get(key) != Some(vote)) {
                        sql_query(
                            "INSERT INTO sticker_file_tag_vote (sticker_file_id, tag, user_id, vote) VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT (sticker_file_id, tag, coalesce(user_id, 0)) DO UPDATE SET vote = excluded.vote, created_at = CURRENT_TIMESTAMP",
                        )
                        .bind::<Text, _>(file)
                        .bind::<Text, _>(tag)
                        .bind::<Nullable<BigInt>, _>(voter)
                        .bind::<BigInt, _>(vote)
                        .execute(conn)?;
                    }
                }
                refresh_public_tags(conn, &changed, min_votes)?;
                QueryResult::Ok(changed.len())
            })
            .map_err(DatabaseError::from)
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
        user: i64,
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
    pub async fn get_user_tag_view(&self, file: &StickerFileId, user: i64) -> Result<Vec<String>, DatabaseError> {
        let file = file.clone();
        let min_votes = self.public_tag_min_votes;
        self.exec(move |conn| {
            let votes = load_votes(conn, &file)?;
            let closure = load_closure(conn, votes.keys().map(|(tag, _)| tag))?;
            Ok(votes::user_view(&votes, &closure, user, min_votes).into_iter().collect())
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_sticker_set_tag_counts(
        &self,
        set_id: &StickerSetId,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        let set_id = set_id.to_string();
        self
            .exec(move |conn| {
                Ok(sticker_file_tag::table
                    .group_by(sticker_file_tag::tag)
                    .select((sticker_file_tag::tag, count_star()))
                    .filter(
                        sticker_file_tag::sticker_file_id.eq_any(
                            sticker::table
                                .filter(sticker::sticker_set_id.eq(set_id))
                                .select((sticker::sticker_file_id)),
                        ),
                    )
                    .order_by(count_star().desc())
                    .load(conn)?)
            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_sticker_set_tag_counts_by_sticker_file_id(
        &self,
        sticker_file_id: &StickerFileId,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        let sticker_file_id = sticker_file_id.to_string();
        self
            .exec(move |conn| {
                let (sticker1, sticker2) = diesel::alias!(sticker as sticker1, sticker as sticker2);

                Ok(sticker_file_tag::table
                    .group_by(sticker_file_tag::tag)
                    .select((sticker_file_tag::tag, count_star()))
                    .filter(
                        sticker_file_tag::sticker_file_id.eq_any(
                            sticker1
                                .filter(
                                    sticker1.field(sticker::sticker_set_id).eq_any(
                                        sticker2
                                            .filter(
                                                sticker2
                                                    .field(sticker::sticker_file_id)
                                                    .eq(&sticker_file_id),
                                            )
                                            .select(sticker2.field(sticker::sticker_set_id)),
                                    ),
                                )
                                .select((sticker1.field(sticker::sticker_file_id))),
                        ),
                    )
                    .order_by(count_star().desc())
                    .load(conn)?)
            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_all_sticker_set_tag_counts_by_owner_id(
        &self,
        owner_id: i64,
    ) -> Result<Vec<(String, i64)>, DatabaseError> {
        self
            .exec(move |conn| {
                Ok(sticker_file_tag::table
                    .group_by(sticker_file_tag::tag)
                    .select((sticker_file_tag::tag, count_star()))
                    .filter(
                        sticker_file_tag::sticker_file_id.eq_any(
                            sticker::table
                                .filter(
                                    sticker::sticker_set_id.eq_any(
                                        sticker_set::table
                                            .filter(sticker_set::created_by_user_id.eq(owner_id))
                                            .select(sticker_set::id),
                                    ),
                                )
                                .select((sticker::sticker_file_id)),
                        ),
                    )
                    .order_by(count_star().desc())
                    .load(conn)?)
            })
            .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_popular_tags(&self, limit: i64, offset: i64) -> Result<Vec<PopularTag>, DatabaseError> {
        self
            .exec(move |conn| {
                let tags = sticker_file_tag::table
                    .group_by((sticker_file_tag::tag))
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
    pub async fn get_all_tag_emoji_pairs(
        &self,
    ) -> Result<Vec<(Emoji, String, i64)>, DatabaseError> {
        self
            .exec(move |conn| {
                let result: Vec<(String, String, i64)> = sticker_file_tag::table
                    .inner_join(
                        sticker::table
                            .on(sticker::sticker_file_id.eq(sticker_file_tag::sticker_file_id)),
                    )
                    .group_by((
                        // TODO: possible to use regular field selectors?
                        sql::<diesel::sql_types::Text>("sticker.emoji"),
                        sql::<diesel::sql_types::Text>("sticker_file_tag.tag"),
                    ))
                    .select((
                        sql::<diesel::sql_types::Text>("sticker.emoji"),
                        sql::<diesel::sql_types::Text>("sticker_file_tag.tag"),
                        count_star(),
                    ))
                    .load(conn)?;

                Ok(result
                    .into_iter()
                    .map(|(emoji, tag, count)| (Emoji::new_from_string_single(&emoji), tag, count))
                    .collect_vec())
            })
            .await
    }
}

fn load_votes(conn: &mut SqliteConnection, file: &StickerFileId) -> QueryResult<Votes> {
    Ok(sticker_file_tag_vote::table
        .filter(sticker_file_tag_vote::sticker_file_id.eq(file))
        .select((sticker_file_tag_vote::tag, sticker_file_tag_vote::user_id, sticker_file_tag_vote::vote))
        .load::<(String, Option<i64>, i64)>(conn)?
        .into_iter()
        .map(|(tag, user, vote)| ((tag, user), vote))
        .collect())
}

#[derive(QueryableByName)]
struct ClosureRow {
    #[diesel(sql_type = Text)]
    tag: String,
    #[diesel(sql_type = Text)]
    implied: String,
}

fn load_closure<'a>(conn: &mut SqliteConnection, tags: impl Iterator<Item = &'a String>) -> QueryResult<Closure> {
    let tags = serde_json::to_string(&tags.collect_vec()).unwrap_or_default();
    let mut closure = Closure::new();
    for row in sql_query("SELECT tag, implied FROM tag_closure WHERE tag != implied AND tag IN (SELECT value FROM json_each(?1))")
        .bind::<Text, _>(tags)
        .load::<ClosureRow>(conn)?
    {
        closure.entry(row.tag).or_default().insert(row.implied);
    }
    Ok(closure)
}

pub(super) fn refresh_public_tags(conn: &mut SqliteConnection, files: &[String], min_votes: i64) -> QueryResult<()> {
    conn.batch_execute("CREATE TEMP TABLE IF NOT EXISTS public_refresh (id TEXT PRIMARY KEY)")?;
    for file in files {
        sql_query("INSERT OR IGNORE INTO public_refresh (id) VALUES (?1)").bind::<Text, _>(file).execute(conn)?;
    }
    let desired = format!(
        "WITH voted AS (
             SELECT sticker_file_id, tag FROM sticker_file_tag_vote WHERE sticker_file_id IN (SELECT id FROM public_refresh)
             GROUP BY sticker_file_id, tag HAVING sum(vote) >= {min_votes}
         ),
         desired AS (SELECT sticker_file_id, tag FROM voted UNION SELECT v.sticker_file_id, c.implied FROM voted v JOIN tag_closure c ON c.tag = v.tag)"
    );
    conn.batch_execute(&format!(
        "{desired}
         DELETE FROM sticker_file_tag WHERE sticker_file_id IN (SELECT id FROM public_refresh)
             AND (sticker_file_id, tag) NOT IN (SELECT sticker_file_id, tag FROM desired);
         {desired}
         INSERT OR IGNORE INTO sticker_file_tag (sticker_file_id, tag) SELECT sticker_file_id, tag FROM desired;
         DELETE FROM public_refresh;"
    ))
}
