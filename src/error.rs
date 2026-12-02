use crate::models::{Modification, ModificationId};

/// What can go wrong while holding, deciding or recording a change.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The gate held a save behind a pending [`Modification`]: nothing was written to the row, and the model keeps the
    /// values it had before the update. Not a failure. [`held`](crate::held) turns it into `Ok(Some(..))`.
    #[error("The change was held for approval (modification {}).", .0.id)]
    Held(Box<Modification>),
    /// A save that needs approval was made inside a transaction the caller opened, where the request would be lost if the
    /// error rolled it back. Nothing was written. Save outside the transaction, or see
    /// [`Options::allow_held_in_transaction`](crate::Options::allow_held_in_transaction).
    #[error("A change to [{0}] needs approval inside an open transaction, which could lose the request.")]
    HeldInTransaction(String),
    /// A diff or a request names a column the model does not have.
    #[error("The model [{model}] has no column [{column}].")]
    UnknownColumn { model: String, column: String },
    /// [`force_approval_create`](crate::Modification::force_approval_create) on a change to an existing row.
    #[error("Modification [{0}] isn't a creation.")]
    NotACreation(ModificationId),
    /// Another request holds the same deferred creation and could not be read. Retry it.
    #[error("Another request holds the creation of [{0}] and could not be read.")]
    CreationContended(String),
    /// Called outside the application's context, such as in a task started with `tokio::spawn`.
    #[error("There is no application context here, so the approval settings cannot be read.")]
    NoApplication,
    /// A model that is not registered with [`Approvals`](crate::Approvals), so a decision cannot reach its rows.
    #[error("The model [{0}] is not registered for approvals. Add it with `Approvals::register::<Model>()`.")]
    UnknownModel(String),
    /// A model key that is not an integer: the tables store `modifiable_id`, `modifier_id` and `approver_id` as integers.
    #[error("The key of [{0}] is not an integer, which the approvals tables require.")]
    UnsupportedKey(String),
    /// A stored row that cannot be applied as it is: a diff that is not an object, or a value its column cannot take.
    #[error("{0}")]
    InvalidData(String),
    /// Settings no request can be held or decided with, such as a quorum below one or a field in two item groups.
    #[error("{0}")]
    InvalidConfiguration(String),
    /// A model on another database connection: the approval tables and the model have to share a transaction.
    #[error(
        "The model [{0}] is not on the default database connection, so its changes cannot be held or decided atomically."
    )]
    UnsupportedConnection(String),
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
    /// The HTTP status of the error: 202 for a held change, 409 for a contended creation, 422 for
    /// [`NotACreation`](Self::NotACreation), the status of a framework error, that of a file the media library refused, and
    /// 500 for the rest.
    ///
    /// A status below 500 shows the message to the client, so errors whose message can quote stored values stay at 500.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::Held(_) => 202,
            Self::CreationContended(_) => 409,
            Self::NotACreation(_) => 422,
            #[cfg(feature = "media")]
            Self::Media(error) => match error {
                spatie_medialibrary::Error::TooBig { .. } => 413,
                spatie_medialibrary::Error::Rejected(_) | spatie_medialibrary::Error::Invalid(_) => 422,
                spatie_medialibrary::Error::NotFound(_) => 404,
                spatie_medialibrary::Error::Conflict(_) => 409,
                _ => 500,
            },
            Self::Framework(error) => error.status().as_u16(),
            _ => 500,
        }
    }
}

/// A transaction only carries the framework's error: one of this crate's that went through it comes back as itself.
impl From<laravel::Error> for Error {
    fn from(error: laravel::Error) -> Self {
        match error.downcast_ref::<Self>() {
            Some(Self::HeldInTransaction(model)) => Self::HeldInTransaction(model.clone()),
            Some(Self::UnknownColumn { model, column }) => {
                Self::UnknownColumn { model: model.clone(), column: column.clone() }
            }
            Some(Self::NotACreation(id)) => Self::NotACreation(*id),
            Some(Self::CreationContended(model)) => Self::CreationContended(model.clone()),
            Some(Self::NoApplication) => Self::NoApplication,
            Some(Self::InvalidData(reason)) => Self::InvalidData(reason.clone()),
            Some(Self::InvalidConfiguration(reason)) => Self::InvalidConfiguration(reason.clone()),
            Some(Self::UnsupportedConnection(model)) => Self::UnsupportedConnection(model.clone()),
            Some(Self::UnknownModel(morph)) => Self::UnknownModel(morph.clone()),
            Some(Self::UnsupportedKey(model)) => Self::UnsupportedKey(model.clone()),
            Some(Self::Unrepresentable(reason)) => Self::Unrepresentable(reason.clone()),
            _ => Self::Framework(error),
        }
    }
}

impl Error {
    /// This error as the framework's, keeping its type for [`held`] and `downcast_ref`, with [`Error::status`].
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_errors_the_request_caused_are_below_500() {
        let missing = Error::Framework(laravel::Error::new(404, std::io::Error::other("gone")));

        for (error, status) in [
            (Error::NotACreation(ModificationId(1)), 422),
            (Error::CreationContended("Client".into()), 409),
            (missing, 404),
            (Error::InvalidData("a stored value".into()), 500),
            (Error::Unrepresentable("a stored value".into()), 500),
            (Error::HeldInTransaction("Client".into()), 500),
        ] {
            assert_eq!(error.status(), status, "{error}");
            assert_eq!(error.into_laravel().status().as_u16(), status);
        }
    }
}
