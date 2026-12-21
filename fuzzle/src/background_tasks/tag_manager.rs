use std::sync::PoisonError;
use std::sync::{Arc, RwLock};

use itertools::Itertools;

use db::{Category, Database, DatabaseError, TagSnapshot};

const FOUND_TAGS_LIMIT: usize = 50;

#[derive(Clone)]
pub struct TagManagerService {
    database: Database,
    snapshot: Arc<RwLock<TagSnapshot>>,
}

impl TagManagerService {
    #[tracing::instrument(skip(database), err(Debug))]
    pub async fn new(database: Database) -> Result<Self, DatabaseError> {
        let snapshot = database.load_tag_snapshot().await?;
        Ok(Self {
            database,
            snapshot: Arc::new(RwLock::new(snapshot)),
        })
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn reload(&self) -> Result<(), DatabaseError> {
        let snapshot = self.database.load_tag_snapshot().await?;
        *self.snapshot.write().unwrap_or_else(PoisonError::into_inner) = snapshot;
        Ok(())
    }

    pub async fn find_tags(&self, query: &[String]) -> Result<Vec<String>, DatabaseError> {
        self.database.find_tags(&query.join(" "), FOUND_TAGS_LIMIT).await
    }

    pub async fn closest_matching_tags(
        &self,
        query: &[String],
    ) -> Result<Vec<(String, Option<String>)>, DatabaseError> {
        let mut result = vec![];
        for q in query {
            result.push((q.clone(), self.database.resolve_tag(q).await?));
        }
        Ok(result)
    }

    pub async fn closest_matching_tag(&self, query: &str) -> Result<Option<String>, DatabaseError> {
        self.database.resolve_tag(query).await
    }

    pub async fn existing_tag(&self, name: &str) -> Result<Option<String>, DatabaseError> {
        self.database.exact_tag(name, false).await
    }

    #[must_use]
    pub fn implied_by(&self, tag: &str) -> Vec<String> {
        self.snapshot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .implied_by
            .get(tag)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .chain([tag.to_owned()])
            .collect()
    }

    #[must_use]
    pub fn get_category(&self, tag: &str) -> Option<Category> {
        self.snapshot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .categories
            .get(tag)
            .copied()
    }

    /// none = tag does not exist
    #[must_use]
    pub fn get_implications(&self, tag: &str) -> Option<Vec<String>> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        snapshot
            .implications
            .get(tag)
            .cloned()
            .or_else(|| snapshot.categories.contains_key(tag).then(Vec::new))
    }

    #[must_use]
    pub fn get_implications_including_self(&self, tag: &str) -> Option<Vec<String>> {
        self.get_implications(tag)
            .map(|tags| tags.into_iter().chain(std::iter::once(tag.to_string())).collect_vec())
    }
}
