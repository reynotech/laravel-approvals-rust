//! The four tables of the package as laravel-rust models.

use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// A change to a model: an audit row if it was saved directly, or a request if it is waiting for approval.
///
/// Holds the change as a diff in `modifications`, and its votes in [`Approval`] and [`Disapproval`] rows.
#[model(hooks, table = "modifications")]
pub struct Modification {
    pub id: i64,
    /// Legacy flag, derived from `flow` and `status` on every write made through this crate.
    #[default]
    pub is_modification: bool,
    /// One of [`Modification::FLOW_DIRECT`] and [`Modification::FLOW_APPROVAL`].
    pub flow: Option<String>,
    /// One of the `STATUS_` constants.
    pub status: Option<String>,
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

impl Modification {
    /// An audit row for a change that was saved directly.
    pub const FLOW_DIRECT: &'static str = "direct";
    /// A change held for approval.
    pub const FLOW_APPROVAL: &'static str = "approval";
    /// Status of a direct audit row.
    pub const STATUS_APPLIED: &'static str = "applied";
    /// Waiting for a decision.
    pub const STATUS_PENDING: &'static str = "pending";
    /// Approved, and applied unless the model has `update_when_approved` off.
    pub const STATUS_APPROVED: &'static str = "approved";
    /// Rejected. This is final: send the change again to retry it.
    pub const STATUS_REJECTED: &'static str = "rejected";
    /// Its items are decided, some approved and some rejected.
    pub const STATUS_PARTIALLY_RESOLVED: &'static str = "partially_resolved";
}

/// A single decidable unit inside a [`Modification`], used only when a model opts into per-group approval with
/// [`Approvable::approvable_item_groups`](crate::Approvable::approvable_item_groups).
#[model(table = "modification_items")]
pub struct ModificationItem {
    pub id: i64,
    pub modification_id: i64,
    pub key: String,
    pub original: Option<Value>,
    pub proposed: Option<Value>,
    #[default]
    pub status: String,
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
    pub modification_id: i64,
    /// Null when the vote is on the whole modification.
    pub modification_item_id: Option<i64>,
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
    pub modification_id: i64,
    /// Null when the vote is on the whole modification.
    pub modification_item_id: Option<i64>,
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

        let library = laravel::resolve::<MediaLibrary>().await?;
        let owner = self.media_owner().map_err(laravel::Error::from)?;
        library.delete_owner(&owner, false).await.map_err(laravel::Error::from)?;

        Ok(())
    }
}
