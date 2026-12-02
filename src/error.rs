use crate::models::Modification;

/// What can go wrong while holding, deciding or recording a change.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The gate held a save behind a pending [`Modification`]: nothing was written to the row, and the model keeps the
    /// values it had before the update. Not a failure. [`held`](crate::held) turns it into `Ok(Some(..))`.
    #[error("The change was held for approval (modification {}).", .0.id)]
    Held(Box<Modification>),
    /// A situation PHP raises as a `LogicException` or `InvalidArgumentException`: a request nowhere to wait, a raw value
    /// that cannot be held, an unknown creation mode.
    #[error("{0}")]
    Logic(String),
    /// A model that is not registered with [`Approvals`](crate::Approvals), so a decision cannot reach its rows.
    #[error("The model [{0}] is not registered for approvals. Add it with `Approvals::register::<Model>()`.")]
    UnknownModel(String),
    /// A model key that is not an integer: the tables store `modifiable_id`, `modifier_id` and `approver_id` as integers.
    #[error("The key of [{0}] is not an integer, which the approvals tables require.")]
    UnsupportedKey(String),
    /// A value the JSON diff cannot carry, such as a non-finite float.
    #[error("{0}")]
    Unrepresentable(String),
    /// The media library refused an image.
    #[cfg(feature = "media")]
    #[error("{0}")]
    Media(spatie_medialibrary::Error),
    /// The database or the framework failed.
    #[error("{0}")]
    Framework(laravel::Error),
}

/// The result of the operations of this crate.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn logic(reason: impl Into<String>) -> Self {
        Self::Logic(reason.into())
    }

    /// The HTTP status of the error: 202 for a held change, 500 for the rest.
    #[must_use]
    pub const fn status(&self) -> u16 {
        match self {
            Self::Held(_) => 202,
            _ => 500,
        }
    }
}

impl From<laravel::Error> for Error {
    fn from(error: laravel::Error) -> Self {
        Self::Framework(error)
    }
}

impl Error {
    /// This error as the framework's, keeping its type for [`held`] and `downcast_ref`, with [`Error::status`].
    #[must_use]
    pub fn into_laravel(self) -> laravel::Error {
        match self {
            Self::Framework(error) => error,
            other => laravel::Error::new(other.status(), other),
        }
    }
}

/// Run a save that may be held, and say whether it was.
///
/// `Ok(None)` means the save went through (with the audit row it produced, if any is known), `Ok(Some(modification))`
/// that the gate held it, and any other error is returned as it came.
///
/// ```ignore
/// match approvals::held(update!(client { billing_address: "x" }).await)? {
///     Some(modification) => println!("waiting for approval: {}", modification.id),
///     None => println!("saved"),
/// }
/// ```
///
/// # Errors
///
/// Returns every error that is not [`Error::Held`].
pub fn held<T>(result: laravel::Result<T>) -> laravel::Result<Option<Modification>> {
    match result {
        Ok(_) => Ok(None),
        Err(error) => match error.downcast_ref::<Error>() {
            Some(Error::Held(modification)) => Ok(Some((**modification).clone())),
            _ => Err(error),
        },
    }
}

#[cfg(feature = "media")]
impl From<spatie_medialibrary::Error> for Error {
    fn from(error: spatie_medialibrary::Error) -> Self {
        Self::Media(error)
    }
}
