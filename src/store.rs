//! Writing [`Modification`] rows and their items, always with the legacy flags in step with `flow` and `status`.

use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value as Json};

use crate::json::diff_md5;
use crate::models::{Flow, ItemStatus, Modification, ModificationId, ModificationItem, Status};
use crate::{Result, Subject, options};

/// How many times a decision or a held change runs when the database cancels it for a deadlock. Inside a caller's
/// transaction it runs once: only the caller can retry that.
pub(crate) const ATTEMPTS: u32 = 3;

/// Rows a legacy application soft deleted are gone. The models do not declare the column, so queries add this.
pub(crate) fn live() -> db::Condition {
    col("deleted_at").is_null()
}

/// Take the key that only one pending request may hold: a unique violation means another one has it.
pub(crate) async fn claim_pending_key(id: ModificationId, key: &str) -> Result<()> {
    db::table("modifications").filter(col("id").eq(id)).update(db::values! { pending_key: key }).await?;

    Ok(())
}

/// Free the key of one request, so an identical one can be held.
pub(crate) async fn release_pending_key(id: ModificationId) -> Result<()> {
    db::table("modifications").filter(col("id").eq(id)).update(db::values! { pending_key: None::<String> }).await?;

    Ok(())
}

/// Free a key held by a request that was closed by something that does not know it, such as a PHP writer.
pub(crate) async fn release_stale_pending_key(key: &str) -> Result<()> {
    db::table("modifications")
        .filter(col("pending_key").eq(key) & (col("status").ne(Status::Pending) | col("deleted_at").is_not_null()))
        .update(db::values! { pending_key: None::<String> })
        .await?;

    Ok(())
}

/// `(is_modification, active)` for a flow and status: direct and applied is an inactive audit row, approval and
/// pending an active pending row, and the other approval statuses an inactive resolved one.
pub(crate) fn legacy_flags(flow: Flow, status: Status) -> (bool, bool) {
    match flow {
        Flow::Direct => (false, false),
        Flow::Approval => (true, status == Status::Pending),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct NewModification {
    pub flow: Flow,
    pub status: Status,
    pub diff: Map<String, Json>,
    pub approvers_required: i32,
    pub disapprovers_required: i32,
    pub operation_id: Option<String>,
    pub event_type: Option<String>,
    pub context: Option<Json>,
    pub occurred_at: Option<Timestamp>,
    pub modifiable_type: Option<String>,
    pub modifiable_id: Option<i64>,
    pub is_update: bool,
    pub meta: Option<Json>,
}

impl NewModification {
    pub(crate) fn new(flow: Flow, status: Status, diff: Map<String, Json>) -> Self {
        Self {
            flow,
            status,
            diff,
            approvers_required: 0,
            disapprovers_required: 0,
            operation_id: None,
            event_type: None,
            context: None,
            occurred_at: None,
            modifiable_type: None,
            modifiable_id: None,
            is_update: true,
            meta: None,
        }
    }
}

/// `meta` as a [`Modification`] keeps it: scalars wrapped in a list, and nothing for an empty value.
pub(crate) fn meta_of(meta: Option<Json>) -> Option<Json> {
    match meta {
        None | Some(Json::Null | Json::Bool(false)) => None,
        Some(Json::Array(items)) if items.is_empty() => None,
        Some(Json::Object(map)) if map.is_empty() => None,
        Some(scalar @ (Json::Bool(_) | Json::Number(_) | Json::String(_))) => Some(Json::Array(vec![scalar])),
        Some(other) => Some(other),
    }
}

pub(crate) async fn insert(new: NewModification) -> Result<Modification> {
    let (is_modification, active) = legacy_flags(new.flow, new.status);
    // PHP's empty array is `[]`, and an empty diff is one.
    let diff = if new.diff.is_empty() { Json::Array(Vec::new()) } else { Json::Object(new.diff) };
    let md5 = diff_md5(&diff);
    let modifier = options::current().modifier;

    let created = Modification::create()
        .is_modification(is_modification)
        .flow(new.flow)
        .status(new.status)
        .event_type(new.event_type)
        .operation_id(new.operation_id)
        .context(new.context)
        .occurred_at(new.occurred_at.unwrap_or_else(|| laravel::now().timestamp()))
        .modifiable_type(new.modifiable_type)
        .modifiable_id(new.modifiable_id)
        .modifier_type(modifier.as_ref().map(|subject: &Subject| subject.morph.clone()))
        .modifier_id(modifier.as_ref().map(|subject| subject.id))
        .active(active)
        .is_update(new.is_update)
        .approvers_required(new.approvers_required)
        .disapprovers_required(new.disapprovers_required)
        .md5(md5)
        .modifications(diff)
        .meta(new.meta)
        .await?;

    Ok(created)
}

/// Close or reopen a modification: set its status, and the legacy flags with it.
pub(crate) async fn set_status(modification: &mut Modification, status: Status) -> Result<()> {
    let (is_modification, active) = legacy_flags(modification.flow.unwrap_or(Flow::Approval), status);

    modification.update().status(status).is_modification(is_modification).active(active).await?;

    // A decided creation can be requested again.
    if !modification.is_update && status != Status::Pending {
        release_pending_key(modification.id).await?;
    }

    Ok(())
}

pub(crate) async fn set_item_status(item: &mut ModificationItem, status: ItemStatus) -> Result<()> {
    item.update().status(status).await?;

    Ok(())
}
