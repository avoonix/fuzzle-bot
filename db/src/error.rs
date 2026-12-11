use thiserror::Error;

#[derive(Debug, Error)]
pub enum DatabaseError {
    #[error("unique constraint violated")]
    UniqueConstraintViolated(String),

    // TODO: these errors are not really database errors, rather application-level errors -> pollutes error log unnecessarily because it is expected that users submit banned stickers and they will simply be informed
    #[error("trying to insert removed set")]
    TryingToInsertRemovedSet,
    #[error("trying to insert removed sticker")]
    TryingToInsertRemovedSticker,

    #[error("migration failed: {0}")]
    Migration(Box<dyn std::error::Error + Send + Sync>),
    #[error("integer out of range")]
    IntConversion(#[from] std::num::TryFromIntError),
    #[error("database task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("serde")]
    Serde(serde_json::Error),
    #[error("diesel")]
    Diesel(diesel::result::Error),
    #[error("deadpool")]
    Deadpool(#[from] deadpool::managed::PoolError<diesel::ConnectionError>),
}

impl From<diesel::result::Error> for DatabaseError {
    fn from(error: diesel::result::Error) -> Self {
        match error {
            diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, error) => {
                Self::UniqueConstraintViolated(error.message().to_string())
            }
            _ => Self::Diesel(error),
        }
    }
}

impl From<serde_json::Error> for DatabaseError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serde(value)
    }
}
