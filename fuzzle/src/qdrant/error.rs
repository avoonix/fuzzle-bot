use std::sync::LazyLock;

use qdrant_client::QdrantError;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum VectorDatabaseError {
    #[error("vector missing: {}", .0)]
    MissingVector(String),
    // #[error("user permission error")]
    // NoPermissionForAction(String),
    // TODO: get rid of anyhow?
    // #[error(transparent)]
    // Other(#[from] anyhow::Error),
    #[error("other: {}", .0)]
    Other(anyhow::Error), // TODO: remove this error?
}

pub trait SensibleQdrantErrorExt<T> {
    fn convert_to_sensible_error(self) -> Result<Option<T>, VectorDatabaseError>;
}

static NOT_FOUND: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::RegexBuilder::new(r"No point with id .+ found")
        .case_insensitive(true)
        .build()
        .expect("static regex to compile")
});

impl<T> SensibleQdrantErrorExt<T> for Result<T, QdrantError> {
    fn convert_to_sensible_error(self) -> Result<Option<T>, VectorDatabaseError> {
        match self {
            Ok(value) => Ok(Some(value)),
            Err(err) => {
                let error_message = err.to_string(); // TODO: is there some way to downcast this instead???
                if NOT_FOUND.is_match(&error_message) {
                    tracing::info!("treating not found error as optional");
                    Ok(None)
                } else {
                    tracing::info!("treating error as actual error");
                    Err(VectorDatabaseError::Other(err.into()))
                }
            }
        }
    }
}

pub trait TimeoutQdrantErrorExt {
    fn empty_on_timeout(self) -> Self;
}

impl<T: Default> TimeoutQdrantErrorExt for Result<T, QdrantError> {
    fn empty_on_timeout(self) -> Self {
        match self {
            Err(QdrantError::ResponseError { status }) if [1, 4, 14].contains(&i32::from(status.code())) => {
                tracing::error!(%status, "the Qdrant server timed out or is unreachable, answering empty");
                Ok(T::default())
            }
            other => other,
        }
    }
}

impl From<anyhow::Error> for VectorDatabaseError {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}

impl From<QdrantError> for VectorDatabaseError {
    fn from(err: QdrantError) -> Self {
        Self::Other(err.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeouts_and_an_unreachable_server_answer_empty_other_errors_stay() {
        let response = |status| Err::<Vec<f32>, _>(QdrantError::ResponseError { status });
        for status in [
            tonic::Status::cancelled("Timeout expired"),
            tonic::Status::deadline_exceeded(""),
            tonic::Status::unavailable(""),
        ] {
            assert_eq!(response(status).empty_on_timeout().expect("empty"), Vec::<f32>::new());
        }
        response(tonic::Status::invalid_argument(""))
            .empty_on_timeout()
            .expect_err("kept error");
        assert_eq!(Ok::<_, QdrantError>(vec![1.0]).empty_on_timeout().expect("ok"), vec![1.0]);
    }
}
