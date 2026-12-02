//! Approval workflows for laravel-rust models.

mod approvable;
mod approver;
mod config;
mod decide;
mod diff;
mod error;
mod gate;
mod json;
#[cfg(feature = "media")]
mod media;
mod models;
mod options;
mod provider;
mod registry;
mod store;
mod subject;

pub use approvable::{Approvable, Dirty, GatesCreation, Policy, serialize_sometimes};
pub use approver::Approver;
pub use config::{Config, Creation, CreationMode, DiffKeys};
pub use decide::Outcome;
pub use error::{Error, Result, held};
pub use gate::{
    Created, Forced, RecordedItem, audit_listener, create, creations, force_modification, gate, modifications_of,
    not_draft, only_drafts, pending_creations, record_modification,
};
pub use json::bytes;
#[cfg(feature = "media")]
pub use media::ImageMeta;
pub use models::{
    Approval, Disapproval, Flow, ItemStatus, Modification, ModificationId, ModificationItem, ModificationItemId, Status,
};
pub use options::{NextSave, Options, Scoped, last_modification, scope};
pub use provider::{ApprovalsBuilder, service_provider};
pub use registry::Approvals;
pub use subject::Subject;

/// A JSON column read and written with dot paths, with the feature `schemaless`:
/// [`laravel-schemaless-attributes`](https://crates.io/crates/laravel-schemaless-attributes).
///
/// List the column in [`Policy::mergeable`] and an approved change merges the top-level keys it changed into the current
/// value. A key is merged by name: one holding a dot is not read as a path.
#[cfg(feature = "schemaless")]
pub use schemaless_attributes as schemaless;

#[doc(hidden)]
pub use laravel as __laravel;

/// Implements `Hooks` for a model with nothing but the approval gate: `updating` sends every update through
/// [`gate`](crate::gate).
///
/// ```ignore
/// #[model(hooks)]
/// pub struct Client { /* columns */ }
///
/// approvals::hooks!(Client);
/// ```
///
/// A model has one `Hooks` impl, so a model with hooks of its own implements `Hooks` by hand and calls
/// `approvals::gate(self, changes).await` from its `updating`.
#[macro_export]
macro_rules! hooks {
    ($($model:ty),+ $(,)?) => {$(
        impl $crate::__laravel::model::Hooks for $model {
            async fn updating(
                &mut self,
                changes: &$crate::__laravel::model::Changes<Self>,
            ) -> $crate::__laravel::Result<()> {
                $crate::gate(self, changes).await
            }
        }
    )+};
}

/// Images attached to a change, with the feature `media`:
/// [`spatie-laravel-medialibrary`](https://crates.io/crates/spatie-laravel-medialibrary).
#[cfg(feature = "media")]
pub use spatie_medialibrary as medialibrary;
