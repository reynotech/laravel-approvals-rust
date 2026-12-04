//! The four tables of the package as laravel-rust models.

use laravel::model::model;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, laravel::prelude::Newtype)]
        pub struct $name(pub i64);

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(formatter)
            }
        }
    };
}

id!(
    /// The key of a [`Modification`].
    ModificationId
);
id!(
    /// The key of a [`ModificationItem`].
    ModificationItemId
);

/// How a [`Modification`] came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::prelude::Enum)]
#[serde(rename_all = "snake_case")]
pub enum Flow {
    /// An audit row for a change that was saved directly.
    Direct,
    /// A change held for approval.
    Approval,
}

/// Where a [`Modification`] stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::prelude::Enum)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Waiting for a decision.
    Pending,
    /// A direct audit row.
    Applied,
    /// Approved, and applied unless the model has `update_when_approved` off.
    Approved,
    /// Rejected. This is final: send the change again to retry it.
    Rejected,
    /// Its items are decided, some approved and some rejected.
    PartiallyResolved,
}

/// Where a [`ModificationItem`] stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::prelude::Enum)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    /// Waiting for a decision.
    #[default]
    Pending,
    /// Approved and written to the model.
    Applied,
    /// Approved, and not written because the model has `update_when_approved` off.
    Approved,
    /// Rejected.
    Rejected,
}

/// A change to a model: an audit row if it was saved directly, or a request if it is waiting for approval.
///
/// Holds the change as a diff in `modifications`, and its votes in [`Approval`] and [`Disapproval`] rows.
#[model(hooks, table = "modifications")]
pub struct Modification {
    pub id: ModificationId,
    /// Legacy flag, derived from `flow` and `status` on every write made through this crate.
    #[default]
    pub is_modification: bool,
    /// `None` only on a legacy row the migrations have not backfilled.
    pub flow: Option<Flow>,
    /// `None` only on a legacy row the migrations have not backfilled.
    pub status: Option<Status>,
    pub event_type: Option<String>,
    pub operation_id: Option<String>,
    pub context: Option<Value>,
    /// When the change was requested or saved.
    pub occurred_at: Option<Timestamp>,
    /// The morph name of the model the change belongs to.
    pub modifiable_type: Option<String>,
    /// Null until a deferred creation is approved.
    pub modifiable_id: Option<i64>,
    pub modifier_type: Option<String>,
    pub modifier_id: Option<i64>,
    /// Legacy flag, derived from `flow` and `status`.
    #[default]
    pub active: bool,
    /// False for a creation.
    #[default]
    pub is_update: bool,
    #[default]
    pub approvers_required: i32,
    #[default]
    pub disapprovers_required: i32,
    /// Identifies an identical pending change.
    pub md5: String,
    /// The diff, keyed by attribute.
    pub modifications: Value,
    pub meta: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// A single decidable unit inside a [`Modification`], used only when a model opts into per-group approval with
/// [`Approvable::approvable_item_groups`](crate::Approvable::approvable_item_groups).
#[model(table = "modification_items")]
pub struct ModificationItem {
    pub id: ModificationItemId,
    pub modification_id: ModificationId,
    pub key: String,
    pub original: Option<Value>,
    pub proposed: Option<Value>,
    #[default]
    pub status: ItemStatus,
    #[default]
    pub approvers_required: i32,
    #[default]
    pub disapprovers_required: i32,
    pub context: Option<Value>,
    pub occurred_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl ModificationItem {
    /// Holds the changed fields that `approvable_item_groups` did not assign to any group.
    pub const KEY_UNGROUPED: &'static str = "_ungrouped";
}

/// One approver's vote for a modification or one of its items.
#[model(table = "approvals")]
pub struct Approval {
    pub id: i64,
    pub modification_id: ModificationId,
    /// Null when the vote is on the whole modification.
    pub modification_item_id: Option<ModificationItemId>,
    pub approver_type: String,
    pub approver_id: i64,
    pub reason: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// One approver's vote against a modification or one of its items.
#[model(table = "disapprovals")]
pub struct Disapproval {
    pub id: i64,
    pub modification_id: ModificationId,
    /// Null when the vote is on the whole modification.
    pub modification_item_id: Option<ModificationItemId>,
    pub disapprover_type: String,
    pub disapprover_id: i64,
    pub reason: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// With the feature `media`, deleting a change deletes the images attached to it; otherwise there is nothing to do.
impl laravel::model::Hooks for Modification {
    #[cfg(feature = "media")]
    async fn deleting(&self) -> laravel::Result<()> {
        use spatie_medialibrary::{HasMedia, MediaLibrary};

        let library = match laravel::resolve::<MediaLibrary>().await {
            Ok(library) => library,
            // The feature is on, perhaps for another crate, and the application has no media library: nothing could
            // have been attached. Cargo unifies features, so the feature alone must not make deleting fail. The framework
            // has no typed error for this, and its version is pinned.
            Err(error)
                if error.to_string().starts_with("there's no `") && error.to_string().contains("MediaLibrary") =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let owner = self.media_owner().map_err(laravel::Error::from)?;
        library.delete_owner(&owner, false).await.map_err(laravel::Error::from)?;

        Ok(())
    }
}
