use laravel::model::Model;

use crate::decide::{decide_item, decide_modification};
use crate::models::{Approval, Disapproval, Modification, ModificationItem};
use crate::{Result, Subject};

/// A model that can cast an approval or a disapproval on a pending [`Modification`] (the `ApprovesChanges` trait and the
/// `Approver` contract), such as your `User`.
///
/// `approve` and `disapprove` decide the whole modification, or every pending item if it has any. All four return
/// `Ok(false)` when the vote was not taken or could not be applied: the approver is not authorized, the change was already
/// decided (or is an audit row), its model no longer exists, or the decision could not be written.
pub trait Approver: Model {
    /// Whether this model may approve the change. Override it to add your rules.
    fn authorized_to_approve(&self, _modification: &Modification) -> bool {
        true
    }

    /// Whether this model may reject the change. Override it to add your rules.
    fn authorized_to_disapprove(&self, _modification: &Modification) -> bool {
        true
    }

    /// Vote to approve a modification, or every pending item if it has any.
    ///
    /// The change is applied once enough approvals are in. The vote and its effect share a transaction.
    fn approve(&self, modification: &Modification, reason: Option<&str>) -> impl Future<Output = Result<bool>> + Send {
        async move {
            if !self.authorized_to_approve(modification) {
                return Ok(false);
            }
            decide_modification(&Subject::of(self)?, modification, reason, true).await
        }
    }

    /// Vote to reject a modification, or every pending item if it has any.
    ///
    /// The change is rejected once enough disapprovals are in, and that rejection is final.
    fn disapprove(&self, modification: &Modification, reason: Option<&str>) -> impl Future<Output = Result<bool>> + Send {
        async move {
            if !self.authorized_to_disapprove(modification) {
                return Ok(false);
            }
            decide_modification(&Subject::of(self)?, modification, reason, false).await
        }
    }

    /// Vote to approve a single item, without touching the others.
    fn approve_item(&self, item: &ModificationItem, reason: Option<&str>) -> impl Future<Output = Result<bool>> + Send {
        async move {
            let Some(modification) = parent(item).await? else { return Ok(false) };
            if !self.authorized_to_approve(&modification) {
                return Ok(false);
            }
            decide_item(&Subject::of(self)?, item, reason, true).await
        }
    }

    /// Vote to reject a single item, without touching the others.
    fn disapprove_item(&self, item: &ModificationItem, reason: Option<&str>) -> impl Future<Output = Result<bool>> + Send {
        async move {
            let Some(modification) = parent(item).await? else { return Ok(false) };
            if !self.authorized_to_disapprove(&modification) {
                return Ok(false);
            }
            decide_item(&Subject::of(self)?, item, reason, false).await
        }
    }

    /// The approvals cast by this model.
    fn approvals(&self) -> impl Future<Output = Result<Vec<Approval>>> + Send {
        async move {
            let who = Subject::of(self)?;
            Ok(Approval::query().filter(Approval::approver_type.eq(who.morph.as_str()) & Approval::approver_id.eq(who.id)).get().await?)
        }
    }

    /// The disapprovals cast by this model.
    fn disapprovals(&self) -> impl Future<Output = Result<Vec<Disapproval>>> + Send {
        async move {
            let who = Subject::of(self)?;
            Ok(Disapproval::query()
                .filter(Disapproval::disapprover_type.eq(who.morph.as_str()) & Disapproval::disapprover_id.eq(who.id))
                .get()
                .await?)
        }
    }
}

async fn parent(item: &ModificationItem) -> Result<Option<Modification>> {
    Ok(Modification::query().filter(Modification::id.eq(item.modification_id)).first().await?)
}
