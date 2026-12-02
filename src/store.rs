//! Writing [`Modification`] rows and their items, always with the legacy flags in step with `flow` and `status`.

use laravel::time::Timestamp;
use serde_json::{Map, Value as Json};

use crate::json::diff_md5;
use crate::models::{Modification, ModificationItem};
use crate::{Result, Subject, options};

/// `(is_modification, active)` for a flow and status: direct and applied is an inactive audit row, approval and
/// pending an active pending row, and the other approval statuses an inactive resolved one.
pub(crate) fn legacy_flags(flow: &str, status: &str) -> (bool, bool) {
    if flow == Modification::FLOW_DIRECT {
        (false, false)
    } else {
        (true, status == Modification::STATUS_PENDING)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct New {
    pub flow: &'static str,
    pub status: &'static str,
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

impl New {
    pub(crate) fn new(flow: &'static str, status: &'static str, diff: Map<String, Json>) -> Self {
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

pub(crate) async fn insert(new: New) -> Result<Modification> {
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
pub(crate) async fn set_status(modification: &mut Modification, status: &str) -> Result<()> {
    let flow = modification.flow.clone().unwrap_or_else(|| Modification::FLOW_APPROVAL.to_owned());
    let (is_modification, active) = legacy_flags(&flow, status);

    modification.update().status(status).is_modification(is_modification).active(active).await?;

    Ok(())
}

pub(crate) async fn set_item_status(item: &mut ModificationItem, status: &str) -> Result<()> {
    item.update().status(status).await?;

    Ok(())
}
