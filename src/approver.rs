use laravel::model::Model;

use crate::decide::{Outcome, decide_item, decide_modification};
use crate::models::{Approval, Disapproval, Modification, ModificationItem};
use crate::store::live;
use crate::{Result, Subject};

/// A model that can cast an approval or a disapproval on a pending [`Modification`] (the `ApprovesChanges` trait and the
/// `Approver` contract), such as your `User`.
///
/// **Nothing is allowed by default**: return `true` from [`authorized_to_approve`](Self::authorized_to_approve) and
/// [`authorized_to_disapprove`](Self::authorized_to_disapprove) for the changes this model may decide. Nothing here
/// compares the approver with the author of the change: do that in these methods if it matters.
///
/// `approve` and `disapprove` decide the whole modification, or every pending item if it has any. All four say what
/// happened with an [`Outcome`].
pub trait Approver: Model {
    /// Whether this model may approve the change. Default: no.
    ///
    /// `modification` is the stored row, read and locked in the decision's transaction, not the copy passed to
    /// [`approve`](Self::approve): keep the check quick.
    fn authorized_to_approve(&self, _modification: &Modification) -> bool {
        false
    }

    /// Whether this model may reject the change. Default: no.
    fn authorized_to_disapprove(&self, _modification: &Modification) -> bool {
        false
    }

    /// Vote to approve a modification, or every pending item if it has any.
    ///
    /// The change is applied once enough approvals are in. The vote and its effect share a transaction.
    fn approve(
        &self,
        modification: &Modification,
        reason: Option<&str>,
    ) -> impl Future<Output = Result<Outcome>> + Send {
        async move {
            let authorized = |stored: &Modification| self.authorized_to_approve(stored);
            decide_modification(Subject::of(self)?, modification.id, reason, true, &authorized).await
        }
    }

    /// Vote to reject a modification, or every pending item if it has any.
    ///
    /// The change is rejected once enough disapprovals are in, and that rejection is final.
    fn disapprove(
        &self,
        modification: &Modification,
        reason: Option<&str>,
    ) -> impl Future<Output = Result<Outcome>> + Send {
        async move {
            let authorized = |stored: &Modification| self.authorized_to_disapprove(stored);
            decide_modification(Subject::of(self)?, modification.id, reason, false, &authorized).await
        }
    }

    /// Vote to approve a single item, without touching the others.
    fn approve_item(
        &self,
        item: &ModificationItem,
        reason: Option<&str>,
    ) -> impl Future<Output = Result<Outcome>> + Send {
        async move {
            let authorized = |stored: &Modification| self.authorized_to_approve(stored);
            decide_item(Subject::of(self)?, item, reason, true, &authorized).await
        }
    }

    /// Vote to reject a single item, without touching the others.
    fn disapprove_item(
        &self,
        item: &ModificationItem,
        reason: Option<&str>,
    ) -> impl Future<Output = Result<Outcome>> + Send {
        async move {
            let authorized = |stored: &Modification| self.authorized_to_disapprove(stored);
            decide_item(Subject::of(self)?, item, reason, false, &authorized).await
        }
    }

    /// The approvals cast by this model.
    fn approvals(&self) -> impl Future<Output = Result<Vec<Approval>>> + Send {
        async move {
            let who = Subject::of(self)?;
            Ok(Approval::query()
                .filter(Approval::approver_type.eq(who.morph.as_str()) & Approval::approver_id.eq(who.id) & live())
                .get()
                .await?)
        }
    }

    /// The disapprovals cast by this model.
    fn disapprovals(&self) -> impl Future<Output = Result<Vec<Disapproval>>> + Send {
        async move {
            let who = Subject::of(self)?;
            Ok(Disapproval::query()
                .filter(
                    Disapproval::disapprover_type.eq(who.morph.as_str())
                        & Disapproval::disapprover_id.eq(who.id)
                        & live(),
                )
                .get()
                .await?)
        }
    }
}
