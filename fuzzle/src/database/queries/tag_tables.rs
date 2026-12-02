use std::collections::{HashMap, HashSet};

use chrono::NaiveDateTime;
use crate::database::BatchExecute;
use diesel::prelude::*;
use crate::database::sql_query;
use diesel::sql_types::{BigInt, Integer, Nullable, Text, Timestamp};
use itertools::Itertools;
use num_traits::FromPrimitive;

use crate::tags::Category;

use super::{Database, DatabaseError};

pub const OWN_TAG: i64 = 0;
pub const E621_TAG: i64 = 1;

const MIN_RESOLVE_SCORE: f64 = 0.7;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct E621Checksums {
    pub tags: Option<String>,
    pub aliases: Option<String>,
    pub implications: Option<String>,
}

#[derive(Debug, Default)]
pub struct TagSnapshot {
    pub categories: HashMap<String, Category>,
    pub implications: HashMap<String, Vec<String>>,
    pub implied_by: HashMap<String, Vec<String>>,
}

#[derive(QueryableByName)]
struct SyncRow {
    #[diesel(sql_type = Timestamp)]
    checked_at: NaiveDateTime,
    #[diesel(sql_type = Nullable<Text>)]
    tags_checksum: Option<String>,
    #[diesel(sql_type = Nullable<Text>)]
    aliases_checksum: Option<String>,
    #[diesel(sql_type = Nullable<Text>)]
    implications_checksum: Option<String>,
}

#[derive(QueryableByName)]
struct Pair {
    #[diesel(sql_type = Text)]
    a: String,
    #[diesel(sql_type = Text)]
    b: String,
}

#[derive(QueryableByName)]
struct CategoryRow {
    #[diesel(sql_type = Text)]
    id: String,
    #[diesel(sql_type = BigInt)]
    category: i64,
}

#[derive(QueryableByName)]
struct Name {
    #[diesel(sql_type = Text)]
    name: String,
}

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = BigInt)]
    count: i64,
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn get_e621_sync(&self) -> Result<Option<(NaiveDateTime, E621Checksums)>, DatabaseError> {
        self.exec(|conn| {
            let row: Option<SyncRow> = sql_query(
                "SELECT e621_checked_at AS checked_at, e621_tags_checksum AS tags_checksum,
                     e621_aliases_checksum AS aliases_checksum, e621_implications_checksum AS implications_checksum
                 FROM bot_state WHERE e621_checked_at IS NOT NULL",
            )
            .get_result(conn)
            .optional()?;
            Ok(row.map(|r| {
                (
                    r.checked_at,
                    E621Checksums {
                        tags: r.tags_checksum,
                        aliases: r.aliases_checksum,
                        implications: r.implications_checksum,
                    },
                )
            }))
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn set_e621_checked(&self, checked_at: NaiveDateTime) -> Result<(), DatabaseError> {
        self.exec(move |conn| {
            sql_query("UPDATE bot_state SET e621_checked_at = ?1")
            .bind::<Timestamp, _>(checked_at)
            .execute(conn)?;
            Ok(())
        })
        .await
    }

    #[tracing::instrument(skip(self, tags), err(Debug))]
    pub async fn replace_e621_tags(
        &self,
        tags: e621::Tags,
        checksums: E621Checksums,
        checked_at: NaiveDateTime,
    ) -> Result<(), DatabaseError> {
        let tag_rows = tags
            .tags
            .iter()
            .map(|t| (&t.name, t.category, t.post_count))
            .collect_vec();
        let tag_rows = serde_json::to_string(&tag_rows)?;
        let aliases = serde_json::to_string(&tags.aliases)?;
        let implications = serde_json::to_string(&tags.implications)?;
        let min_votes = self.public_tag_min_votes;
        self.exec(move |conn| {
            conn.immediate_transaction::<_, DatabaseError, _>(|conn| {
                for (delete, insert, rows) in [
                    (
                        "DELETE FROM e621_tag",
                        "INSERT OR IGNORE INTO e621_tag (name, category, post_count) SELECT value ->> 0, value ->> 1, value ->> 2 FROM json_each(?1)",
                        &tag_rows,
                    ),
                    (
                        "DELETE FROM e621_alias",
                        "INSERT OR IGNORE INTO e621_alias (alias, tag) SELECT value ->> 0, value ->> 1 FROM json_each(?1)",
                        &aliases,
                    ),
                    (
                        "DELETE FROM e621_implication",
                        "INSERT OR IGNORE INTO e621_implication (tag, implied) SELECT value ->> 0, value ->> 1 FROM json_each(?1)",
                        &implications,
                    ),
                ] {
                    sql_query(delete).execute(conn)?;
                    sql_query(insert).bind::<Text, _>(rows).execute(conn)?;
                }
                sql_query(
                    "UPDATE bot_state SET e621_checked_at = ?1, e621_tags_checksum = ?2,
                         e621_aliases_checksum = ?3, e621_implications_checksum = ?4",
                )
                .bind::<Timestamp, _>(checked_at)
                .bind::<Nullable<Text>, _>(&checksums.tags)
                .bind::<Nullable<Text>, _>(&checksums.aliases)
                .bind::<Nullable<Text>, _>(&checksums.implications)
                .execute(conn)?;
                Self::rebuild_tag_tables(conn, min_votes)
            })
        })
        .await
    }

    pub(super) fn rebuild_tag_tables(conn: &mut SqliteConnection, min_votes: i64) -> Result<(), DatabaseError> {
        conn.batch_execute(
            "DELETE FROM tag WHERE source = 1;
             INSERT OR IGNORE INTO tag (id, category, post_count, source)
             SELECT name, category, post_count, 1 FROM e621_tag;

             DELETE FROM tag_alias;
             INSERT OR IGNORE INTO tag_alias (alias, tag, source)
             SELECT j.value, t.id, 0 FROM tag t JOIN json_each(t.aliases) j
             WHERE t.source = 0 AND t.aliases IS NOT NULL ORDER BY t.id;
             INSERT OR IGNORE INTO tag_alias (alias, tag, source) SELECT alias, tag, 1 FROM e621_alias;
             DELETE FROM tag_alias WHERE alias IN (SELECT id FROM tag);"
        )?;

        conn.batch_execute(
            "DELETE FROM tag_closure;
             WITH RECURSIVE
                 edge(tag, implied) AS (
                     SELECT t.id, coalesce(a.tag, j.value)
                     FROM tag t JOIN json_each(t.implications) j LEFT JOIN tag_alias a ON a.alias = j.value
                     WHERE t.source = 0 AND t.implications IS NOT NULL
                     UNION SELECT tag, implied FROM e621_implication
                 ),
                 closure(tag, implied) AS (
                     SELECT id, id FROM tag
                     UNION SELECT tag, tag FROM edge UNION SELECT implied, implied FROM edge
                     UNION SELECT c.tag, e.implied FROM closure c JOIN edge e ON e.tag = c.implied
                 )
             INSERT INTO tag_closure (tag, implied) SELECT tag, implied FROM closure;"
        )?;

        let renamed: Vec<String> = sql_query(
            "SELECT DISTINCT sticker_file_id AS name FROM sticker_file_tag_vote WHERE tag IN (SELECT alias FROM tag_alias)",
        )
        .load::<Name>(conn)?
        .into_iter()
        .map(|row| row.name)
        .collect();
        conn.batch_execute(
            "DELETE FROM tag_name_fts;
             INSERT INTO tag_name_fts (name, tag) SELECT id, id FROM tag UNION ALL SELECT alias, tag FROM tag_alias;

             INSERT OR IGNORE INTO sticker_file_tag (sticker_file_id, tag, created_at)
             SELECT s.sticker_file_id, a.tag, s.created_at
             FROM sticker_file_tag s JOIN tag_alias a ON a.alias = s.tag;
             DELETE FROM sticker_file_tag WHERE tag IN (SELECT alias FROM tag_alias);
             INSERT INTO sticker_file_tag_vote (sticker_file_id, tag, user_id, vote, created_at)
             SELECT v.sticker_file_id, a.tag, v.user_id, v.vote, v.created_at
             FROM sticker_file_tag_vote v JOIN tag_alias a ON a.alias = v.tag WHERE true
             ON CONFLICT (sticker_file_id, tag, coalesce(user_id, 0)) DO UPDATE SET vote = excluded.vote, created_at = excluded.created_at
             WHERE excluded.created_at > sticker_file_tag_vote.created_at;
             DELETE FROM sticker_file_tag_vote WHERE tag IN (SELECT alias FROM tag_alias);
             UPDATE user SET blacklist = (
                 SELECT json_group_array(DISTINCT coalesce(a.tag, j.value))
                 FROM json_each(user.blacklist) j LEFT JOIN tag_alias a ON a.alias = j.value
             )
             WHERE EXISTS (SELECT 1 FROM json_each(user.blacklist) j JOIN tag_alias a ON a.alias = j.value);",
        )?;
        super::sticker_tagging::refresh_public_tags(conn, &renamed, min_votes)?;
        Ok(())
    }

    /// Builds the derived tag tables if they have never been built, e.g. on the first start after the migration.
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn build_tag_tables_if_missing(&self) -> Result<bool, DatabaseError> {
        let min_votes = self.public_tag_min_votes;
        self.exec(move |conn| {
            conn.immediate_transaction(|conn| {
                let built: Count = sql_query("SELECT EXISTS (SELECT 1 FROM tag_closure) AS count").get_result(conn)?;
                if built.count == 1 {
                    return Ok(false);
                }
                Self::rebuild_tag_tables(conn, min_votes)?;
                Ok(true)
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn load_tag_snapshot(&self) -> Result<TagSnapshot, DatabaseError> {
        self.exec(|conn| {
            let categories: Vec<CategoryRow> = sql_query("SELECT id, category FROM tag").load(conn)?;
            let closure: Vec<Pair> =
                sql_query("SELECT tag AS a, implied AS b FROM tag_closure WHERE tag != implied ORDER BY tag, implied")
                    .load(conn)?;
            let mut snapshot = TagSnapshot::default();
            for row in categories {
                let category = Category::from_i64(row.category).unwrap_or_default();
                snapshot.categories.insert(row.id, category);
            }
            for row in closure {
                snapshot.implied_by.entry(row.b.clone()).or_default().push(row.a.clone());
                snapshot.implications.entry(row.a).or_default().push(row.b);
            }
            Ok(snapshot)
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn find_tags(&self, query: &str, limit: usize) -> Result<Vec<String>, DatabaseError> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Ok(vec![]);
        }
        let (prefix, trigram) = self.scored_matches(&query).await?;
        Ok(prefix.into_iter().chain(trigram).map(|(tag, _)| tag).unique().take(limit).collect())
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn resolve_tag(&self, name: &str) -> Result<Option<String>, DatabaseError> {
        let name = name.trim().to_lowercase();
        if name.is_empty() {
            return Ok(None);
        }
        let exact = self.exact_tag(&name, true).await?;
        if exact.is_some() {
            return Ok(exact);
        }
        let (prefix, trigram) = self.scored_matches(&name).await?;
        let best = match (prefix.into_iter().next(), trigram.into_iter().next()) {
            (Some(p), Some(t)) => Some(if p.1 > t.1 { p } else { t }),
            (p, t) => p.or(t),
        };
        Ok(best.filter(|(_, score)| *score >= MIN_RESOLVE_SCORE).map(|(tag, _)| tag))
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn exact_tag(&self, name: &str, include_stored: bool) -> Result<Option<String>, DatabaseError> {
        let name = name.to_owned();
        self.exec(move |conn| {
            let row: Option<Pair> = sql_query(
                "SELECT id AS a, id AS b FROM tag WHERE id = ?1
                 UNION ALL SELECT tag AS a, tag AS b FROM tag_alias WHERE alias = ?1
                 UNION ALL SELECT * FROM (SELECT tag AS a, tag AS b FROM sticker_file_tag WHERE ?2 AND tag = ?1 LIMIT 1)
                 LIMIT 1",
            )
            .bind::<Text, _>(&name)
            .bind::<diesel::sql_types::Bool, _>(include_stored)
            .get_result(conn)
            .optional()?;
            Ok(row.map(|r| r.a))
        })
        .await
    }

    async fn scored_matches(&self, query: &str) -> Result<(Vec<(String, f64)>, Vec<(String, f64)>), DatabaseError> {
        let rows = self
            .exec({
                let query = query.to_owned();
                move |conn| {
                let prefix: Vec<Pair> = sql_query(
                    "SELECT tag AS a, name AS b FROM tag_name_fts WHERE name GLOB ?1 ORDER BY length(name), name LIMIT 20",
                )
                .bind::<Text, _>(format!("{}*", escape_glob(&query)))
                .load(conn)?;
                let trigrams = query
                    .chars()
                    .collect_vec()
                    .windows(3)
                    .map(|w| format!("\"{}\"", w.iter().collect::<String>().replace('"', "\"\"")))
                    .unique()
                    .join(" OR ");
                let similar: Vec<Pair> = if trigrams.is_empty() {
                    vec![]
                } else {
                    sql_query("SELECT tag AS a, name AS b FROM tag_name_fts WHERE tag_name_fts MATCH ?1 ORDER BY rank LIMIT 200")
                        .bind::<Text, _>(trigrams)
                        .load(conn)?
                };
                Ok::<_, DatabaseError>((prefix, similar))
            }})
            .await?;
        let length = |s: &str| s.chars().count() as f64;
        let prefix = rows.0.into_iter().map(|r| (r.a, length(query) / length(&r.b))).collect();
        let wanted = padded_trigrams(query);
        let trigram = rows
            .1
            .into_iter()
            .filter_map(|r| {
                let found = padded_trigrams(&r.b);
                let shared = wanted.intersection(&found).count();
                (shared >= wanted.len() / 2).then(|| (r.a, shared as f64 / wanted.union(&found).count() as f64))
            })
            .sorted_by(|(_, a), (_, b)| b.total_cmp(a))
            .take(20)
            .collect();
        Ok((prefix, trigram))
    }
}

fn padded_trigrams(text: &str) -> HashSet<String> {
    format!("__{text}__").chars().collect_vec().windows(3).map(|w| w.iter().collect()).collect()
}

fn escape_glob(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '*' | '?' | '[' => format!("[{c}]"),
            c => c.to_string(),
        })
        .collect()
}

