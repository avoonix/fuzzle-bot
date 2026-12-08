use crate::bot::InternalError;

pub trait Required<T> {
    fn required(self) -> Result<T, InternalError>;
}

impl<T> Required<T> for Option<T> {
    fn required(self) -> Result<T, InternalError> {
        self.map_or_else(
            || {
                Err(InternalError::UnexpectedNone {
                    type_name: std::any::type_name::<T>().to_string(),
                })
            },
            |value| Ok(value),
        )
    }
}
