//! Approval workflows for laravel-rust models.

mod approvable;
mod approver;
mod config;
mod decide;
mod diff;
mod error;
mod gate;
mod json;
mod models;
mod options;
mod provider;
mod registry;
mod store;
mod subject;

pub use approver::Approver;
pub use approvable::{Approvable, Attributes, Dirty, GatesCreation, Policy};
pub use config::{Config, Creation, CreationMode, DiffKeys};
pub use gate::{Created, Forced, RecordedItem, force_modification, audit_listener, create, creations, gate, modifications_of, not_draft, only_drafts, pending_creations, record_modification};
pub use error::{Error, Result, held};
pub use models::{Approval, Disapproval, Modification, ModificationItem};
pub use options::{Options, Scoped, last_modification, scope};
pub use provider::{ApprovalsBuilder, service_provider};
pub use registry::Approvals;
pub use subject::Subject;

/// A JSON column read and written with dot paths, with the feature `schemaless`:
/// [`laravel-schemaless-attributes`](https://crates.io/crates/laravel-schemaless-attributes).
///
/// List the column in [`Policy::mergeable`] and an approved change merges its sub-keys into the current value, as PHP does
/// for an attribute exposing `set($key, $value)`.
#[cfg(feature = "schemaless")]
pub use schemaless_attributes as schemaless;
