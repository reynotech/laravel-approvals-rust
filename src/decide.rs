//! Deciding a change: votes, applying a decision to the model, and forcing one with no votes.

use std::sync::Arc;

use laravel::db;
use serde_json::Value as Json;

use crate::diff;
use crate::models::{Approval, Disapproval, Modification, ModificationItem};
use crate::registry::{ModelHandle, Row};
use crate::store;
use crate::{Approvals, Config, Error, Result, Subject};

/// Undoes a whole decision from inside its transaction when one of its items could not be applied, so a vote cannot leave a
/// modification half decided. Never reaches the caller.
#[derive(Debug, thiserror::Error)]
#[error("The decision could not be applied.")]
struct VoteNotApplied;

fn not_applied() -> laravel::Error {
    laravel::Error::new(500, VoteNotApplied)
}

fn was_not_applied(error: &laravel::Error) -> bool {
    error.downcast_ref::<VoteNotApplied>().is_some()
}

fn inside(result: Result<()>) -> laravel::Result<()> {
    result.map_err(Error::into_laravel)
}

impl Modification {
    /// Whether this row is still waiting for a decision. Anything else, including a direct audit row, cannot take a vote:
    /// applying it again would overwrite whatever changed since.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.flow.as_deref() == Some(Self::FLOW_APPROVAL) && self.status.as_deref() == Some(Self::STATUS_PENDING)
    }

    /// Whether this requests or records a new row, not a change to an existing one.
    #[must_use]
    pub const fn is_creation(&self) -> bool {
        !self.is_update
    }

    /// The model this change belongs to, if it is a row that exists (or is hidden while its creation waits).
    #[must_use]
    pub fn modifiable(&self) -> Option<Subject> {
        Some(Subject::new(self.modifiable_type.clone()?, self.modifiable_id?))
    }

    /// The model recorded as the author of the change.
    #[must_use]
    pub fn modifier_subject(&self) -> Option<Subject> {
        Some(Subject::new(self.modifier_type.clone()?, self.modifier_id?))
    }

    /// The separately decidable parts of this change, if the model defines any.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn items(&self) -> Result<Vec<ModificationItem>> {
        Ok(ModificationItem::query().filter(ModificationItem::modification_id.eq(self.id)).order_by(ModificationItem::id).get().await?)
    }

    /// The approvals cast on this modification and on its items.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn approvals(&self) -> Result<Vec<Approval>> {
        Ok(Approval::query().filter(Approval::modification_id.eq(self.id)).get().await?)
    }

    /// The disapprovals cast on this modification and on its items.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn disapprovals(&self) -> Result<Vec<Disapproval>> {
        Ok(Disapproval::query().filter(Disapproval::modification_id.eq(self.id)).get().await?)
    }

    /// Approvals still missing (`approvers_remaining`). Votes on items do not count.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn approvers_remaining(&self) -> Result<i64> {
        let cast = Approval::query()
            .filter(Approval::modification_id.eq(self.id) & Approval::modification_item_id.is_null())
            .count()
            .await?;
        Ok(i64::from(self.approvers_required) - i64::try_from(cast).unwrap_or(i64::MAX))
    }

    /// Disapprovals still missing (`disapprovers_remaining`). Votes on items do not count.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn disapprovers_remaining(&self) -> Result<i64> {
        let cast = Disapproval::query()
            .filter(Disapproval::modification_id.eq(self.id) & Disapproval::modification_item_id.is_null())
            .count()
            .await?;
        Ok(i64::from(self.disapprovers_required) - i64::try_from(cast).unwrap_or(i64::MAX))
    }

    /// Only the rows flagged `active`, which are the pending ones (`scopeActiveOnly`).
    #[must_use]
    pub fn active_only() -> db::Condition {
        Self::active.eq(true)
    }

    /// Only the rows not flagged `active`: audit rows and decided changes (`scopeInactiveOnly`).
    #[must_use]
    pub fn inactive_only() -> db::Condition {
        Self::active.eq(false)
    }

    /// Only changes to existing rows (`scopeChanges`).
    #[must_use]
    pub fn changes() -> db::Condition {
        Self::is_update.eq(true)
    }

    /// Only creations (`scopeCreations`).
    #[must_use]
    pub fn creations() -> db::Condition {
        Self::is_update.eq(false)
    }

    /// Whether the model this change belongs to still exists, including a row hidden while its creation waits for approval
    /// (`modifiableWithDrafts`).
    ///
    /// # Errors
    ///
    /// The database's errors, and [`Error::UnknownModel`] for a model that is not registered.
    pub async fn modifiable_exists(&self) -> Result<bool> {
        let approvals = Approvals::resolve().await?;
        modifiable_row(&approvals, self, false).await.map(|row| row.is_some())
    }

    /// Recomputes this modification's status from its items' statuses. Returns the current status when there are no items,
    /// since a modification without items is decided as a whole.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn recalculate_status_from_items(&mut self) -> Result<String> {
        let statuses: Vec<String> =
            self.items().await?.into_iter().map(|item| item.status).collect();

        if statuses.is_empty() {
            return Ok(self.status.clone().unwrap_or_default());
        }

        let status = if statuses.iter().any(|s| s == "pending") {
            Self::STATUS_PENDING
        } else if statuses.iter().all(|s| s == "applied" || s == "approved") {
            Self::STATUS_APPROVED
        } else if statuses.iter().all(|s| s == "rejected") {
            Self::STATUS_REJECTED
        } else {
            Self::STATUS_PARTIALLY_RESOLVED
        };

        store::set_status(self, status).await?;

        Ok(status.to_owned())
    }

    /// Apply a pending change or creation with no vote. Skips the votes, not the rules: only a pending change can be
    /// forced, and a rejected item stays rejected. All or nothing, and it returns nothing: check `status` afterwards.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn force_approval_update(&mut self) -> Result<()> {
        let status = self.status.clone();
        let approvals = Approvals::resolve().await?;
        let id = self.id;

        let result = db::transaction(async |_tx| inside(force(&approvals, id).await)).await;

        match result {
            Ok(()) => {}
            Err(error) if was_not_applied(&error) => {
                self.status = status;
                return Ok(());
            }
            Err(error) => {
                self.status = status;
                return Err(error.into());
            }
        }

        if let Some(fresh) = self.fresh().await? {
            *self = fresh;
        }

        Ok(())
    }

    /// [`force_approval_update`](Self::force_approval_update) for a creation, refusing anything else: a query that went
    /// wrong must not apply a change to an existing row under this name.
    ///
    /// # Errors
    ///
    /// [`Error::Logic`] when this is not a creation.
    pub async fn force_approval_create(&mut self) -> Result<()> {
        if !self.is_creation() {
            return Err(Error::logic(format!("Modification [{}] isn't a creation.", self.id)));
        }

        self.force_approval_update().await
    }
}

async fn modifiable_row(approvals: &Approvals, modification: &Modification, lock: bool) -> Result<Option<Row>> {
    let (Some(morph), Some(id)) = (modification.modifiable_type.as_deref(), modification.modifiable_id) else {
        return Ok(None);
    };

    approvals.handle(morph)?.load(id, lock).await
}

async fn modifiable_is_missing(approvals: &Approvals, modification: &Modification) -> Result<bool> {
    Ok(modification.modifiable_id.is_some() && modifiable_row(approvals, modification, false).await?.is_none())
}

fn handle_of<'a>(approvals: &'a Approvals, modification: &Modification) -> Result<&'a Arc<dyn ModelHandle>> {
    approvals.handle(modification.modifiable_type.as_deref().unwrap_or_default())
}

async fn locked(id: i64) -> Result<Option<Modification>> {
    Ok(Modification::query().filter(Modification::id.eq(id)).lock_for_update().first().await?)
}

/// Carry out a decision on a modification: write the diff on approval, and close the modification. Votes call this once
/// they reach the required count.
async fn apply_changes(
    approvals: &Approvals,
    handle: &Arc<dyn ModelHandle>,
    row: Option<Row>,
    modification: &mut Modification,
    approved: bool,
) -> Result<()> {
    let policy = handle.policy();
    let config = Config::from_app();

    if modification.is_creation() {
        return apply_creation(handle, row, modification, approved).await;
    }

    // Its items are decided one by one: writing the whole diff would apply the rejected ones too.
    if !modification.items().await?.is_empty() {
        for mut item in modification.items().await?.into_iter().filter(|item| item.status == "pending") {
            let row = modifiable_row(approvals, modification, true).await?;
            apply_item(handle, row, modification, &mut item, approved).await?;
        }

        modification.recalculate_status_from_items().await?;

        return Ok(());
    }

    if approved {
        if policy.update_when_approved {
            let row = row.ok_or_else(|| Error::logic("The model of this change no longer exists."))?;
            let diff = diff_of(modification);
            let writes = {
                let read = |column: &str| row.json(column);
                diff::writes(&diff, Some(&read), &policy, &config)?
            };
            handle.write(&row, writes).await?;
        }

        if policy.delete_when_approved {
            modification.clone().delete().await?;
        } else {
            store::set_status(modification, Modification::STATUS_APPROVED).await?;
        }
    } else if policy.delete_when_disapproved {
        modification.clone().delete().await?;
    } else {
        store::set_status(modification, Modification::STATUS_REJECTED).await?;
    }

    let _ = approvals;

    Ok(())
}

fn diff_of(modification: &Modification) -> serde_json::Map<String, Json> {
    modification.modifications.as_object().cloned().unwrap_or_default()
}

/// Each pending row is decided by its own shape: one with a modifiable is a draft row, already inserted; one without is a
/// deferred creation, inserted only now.
async fn apply_creation(
    handle: &Arc<dyn ModelHandle>,
    row: Option<Row>,
    modification: &mut Modification,
    approved: bool,
) -> Result<()> {
    let policy = handle.policy();

    if approved {
        match row {
            Some(row) => handle.set_flag(row.key, &handle.draft_column(), false).await?,
            None => {
                let config = Config::from_app();
                let writes = diff::writes(&diff_of(modification), None, &policy, &config)?;
                let id = handle.insert(writes, modification.occurred_at).await?;
                modification.update().modifiable_id(id).await?;
            }
        }
    } else if let Some(row) = row {
        handle.delete(row.key).await?;
    }

    if if approved { policy.delete_when_approved } else { policy.delete_when_disapproved } {
        modification.clone().delete().await?;
    } else {
        store::set_status(modification, if approved { Modification::STATUS_APPROVED } else { Modification::STATUS_REJECTED }).await?;
    }

    Ok(())
}

/// Applies (or rejects) a single item's proposed values, touching only the fields captured in that item.
async fn apply_item(
    handle: &Arc<dyn ModelHandle>,
    row: Option<Row>,
    modification: &Modification,
    item: &mut ModificationItem,
    approved: bool,
) -> Result<()> {
    let policy = handle.policy();

    if !approved {
        return store::set_item_status(item, "rejected").await;
    }

    if policy.update_when_approved {
        let config = Config::from_app();
        let row = row.ok_or_else(|| Error::logic("The model of this change no longer exists."))?;
        let diff = diff::item_to_diff(item.original.as_ref(), item.proposed.as_ref(), &modification.modifications, &config);
        let writes = {
            let read = |column: &str| row.json(column);
            diff::writes(&diff, Some(&read), &policy, &config)?
        };
        handle.write(&row, writes).await?;
    }

    store::set_item_status(item, if policy.update_when_approved { "applied" } else { "approved" }).await
}

async fn force(approvals: &Approvals, id: i64) -> Result<()> {
    let Some(mut fresh) = locked(id).await? else { return Ok(()) };
    if !fresh.is_pending() {
        return Ok(());
    }

    let handle = handle_of(approvals, &fresh)?.clone();
    let row = modifiable_row(approvals, &fresh, true).await?;

    // A row that is gone cannot be changed. A creation with no row yet is inserted.
    if fresh.modifiable_id.is_some() && row.is_none() {
        return Ok(());
    }

    let items = fresh.items().await?;

    if items.is_empty() {
        apply_changes(approvals, &handle, row, &mut fresh, true).await?;

        if locked(id).await?.is_some_and(|m| m.is_pending()) {
            return Err(Error::Framework(not_applied()));
        }

        return Ok(());
    }

    for mut item in items.into_iter().filter(|item| item.status == "pending") {
        let row = modifiable_row(approvals, &fresh, true).await?;
        apply_item(&handle, row, &fresh, &mut item, true).await?;

        if item.status == "pending" {
            return Err(Error::Framework(not_applied()));
        }
    }

    fresh.recalculate_status_from_items().await?;

    Ok(())
}

/// Each approver holds one vote per decision. The reason is only data: it is not part of the lookup, or voting again with a
/// different one would add a second vote that counted toward the quota.
async fn record_vote(actor: &Subject, modification: &Modification, item: Option<&ModificationItem>, reason: Option<&str>, approving: bool) -> Result<()> {
    let item_id = item.map(|item| item.id);

    macro_rules! decision {
        ($model:ident, $type:ident, $id:ident) => {
            $model::query().filter(
                $model::modification_id.eq(modification.id)
                    & match item_id {
                        Some(id) => $model::modification_item_id.eq(id),
                        None => $model::modification_item_id.is_null(),
                    }
                    & $model::$type.eq(actor.morph.as_str())
                    & $model::$id.eq(actor.id),
            )
        };
    }

    if approving {
        decision!(Disapproval, disapprover_type, disapprover_id).delete().await?;

        if decision!(Approval, approver_type, approver_id).first().await?.is_none() {
            Approval::create()
                .modification_id(modification.id)
                .modification_item_id(item_id)
                .approver_type(actor.morph.as_str())
                .approver_id(actor.id)
                .reason(reason.map(str::to_owned))
                .await?;
        }
    } else {
        decision!(Approval, approver_type, approver_id).delete().await?;

        if decision!(Disapproval, disapprover_type, disapprover_id).first().await?.is_none() {
            Disapproval::create()
                .modification_id(modification.id)
                .modification_item_id(item_id)
                .disapprover_type(actor.morph.as_str())
                .disapprover_id(actor.id)
                .reason(reason.map(str::to_owned))
                .await?;
        }
    }

    Ok(())
}

async fn item_remaining(item: &ModificationItem, approving: bool) -> Result<i64> {
    let cast = if approving {
        Approval::query().filter(Approval::modification_item_id.eq(item.id)).count().await?
    } else {
        Disapproval::query().filter(Disapproval::modification_item_id.eq(item.id)).count().await?
    };
    let required = if approving { item.approvers_required } else { item.disapprovers_required };

    Ok(i64::from(required) - i64::try_from(cast).unwrap_or(i64::MAX))
}

async fn fresh_item(id: i64) -> Result<Option<ModificationItem>> {
    Ok(ModificationItem::query().filter(ModificationItem::id.eq(id)).first().await?)
}

async fn cast_item_vote(approvals: &Approvals, actor: &Subject, item: &ModificationItem, reason: Option<&str>, approving: bool) -> Result<bool> {
    let mut modification = Modification::query()
        .filter(Modification::id.eq(item.modification_id))
        .first()
        .await?
        .ok_or_else(|| Error::logic("The modification of this item no longer exists."))?;

    record_vote(actor, &modification, Some(item), reason, approving).await?;

    let mut item = fresh_item(item.id).await?.ok_or_else(|| Error::logic("The item no longer exists."))?;
    let reached = item_remaining(&item, approving).await? <= 0;

    if reached {
        let handle = handle_of(approvals, &modification)?.clone();
        let row = modifiable_row(approvals, &modification, true).await?;
        apply_item(&handle, row, &modification, &mut item, approving).await?;
    }

    modification.recalculate_status_from_items().await?;

    Ok(!reached || item.status != "pending")
}

pub(crate) async fn decide_modification(actor: &Subject, modification: &Modification, reason: Option<&str>, approving: bool) -> Result<bool> {
    let approvals = Approvals::resolve().await?;
    let id = modification.id;

    // The vote and its effect share a transaction, and the row is locked and read again inside it: a failed write leaves no
    // vote behind, and two approvers cannot both decide the same change.
    let result = db::transaction(async |_tx| {
        let decided = async {
            let Some(mut locked) = locked(id).await? else { return Ok(false) };

            if !locked.is_pending() || (approving && modifiable_is_missing(&approvals, &locked).await?) {
                return Ok(false);
            }

            let items = locked.items().await?;
            if !items.is_empty() {
                for item in items.into_iter().filter(|item| item.status == "pending") {
                    if !cast_item_vote(&approvals, actor, &item, reason, approving).await? {
                        return Err(Error::Framework(not_applied()));
                    }
                }

                return Ok(true);
            }

            record_vote(actor, &locked, None, reason, approving).await?;

            let remaining = if approving { locked.approvers_remaining().await? } else { locked.disapprovers_remaining().await? };
            let reached = remaining <= 0;

            if reached {
                let handle = handle_of(&approvals, &locked)?.clone();
                let row = modifiable_row(&approvals, &locked, true).await?;
                apply_changes(&approvals, &handle, row, &mut locked, approving).await?;

                if Modification::query().filter(Modification::id.eq(id)).first().await?.is_some_and(|m| m.is_pending()) {
                    return Err(Error::Framework(not_applied()));
                }
            }

            Ok(true)
        };

        decided.await.map_err(Error::into_laravel)
    })
    .await;

    settle(result)
}

pub(crate) async fn decide_item(actor: &Subject, item: &ModificationItem, reason: Option<&str>, approving: bool) -> Result<bool> {
    let approvals = Approvals::resolve().await?;
    let (item_id, modification_id) = (item.id, item.modification_id);

    let result = db::transaction(async |_tx| {
        let decided = async {
            let locked = locked(modification_id).await?;
            let fresh = fresh_item(item_id).await?;

            let (Some(locked), Some(fresh)) = (locked, fresh) else { return Ok(false) };

            if fresh.status != "pending" || (approving && modifiable_is_missing(&approvals, &locked).await?) {
                return Ok(false);
            }

            if !cast_item_vote(&approvals, actor, &fresh, reason, approving).await? {
                return Err(Error::Framework(not_applied()));
            }

            Ok(true)
        };

        decided.await.map_err(Error::into_laravel)
    })
    .await;

    settle(result)
}

fn settle(result: laravel::Result<bool>) -> Result<bool> {
    match result {
        Ok(decided) => Ok(decided),
        Err(error) if was_not_applied(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}
