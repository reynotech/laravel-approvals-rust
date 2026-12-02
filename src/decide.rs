//! Deciding a change: votes, applying a decision to the model, and forcing one with no votes.

use std::collections::HashSet;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::db::{self, col};
use laravel::model::Model;
use serde_json::Value as Json;

use crate::diff;
use crate::json::same_value;
use crate::models::{
    Approval, Disapproval, Flow, ItemStatus, Modification, ModificationId, ModificationItem, ModificationItemId, Status,
};
use crate::registry::{ModelHandle, Row};
use crate::store::{self, ATTEMPTS, live};
use crate::{Approvals, Config, Error, Policy, Result, Subject};

/// What a vote, or a forced approval, did. Everything but [`Counted`](Self::Counted), [`Approved`](Self::Approved) and
/// [`Rejected`](Self::Rejected) leaves the database as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a decision can be refused without being an error"]
pub enum Outcome {
    /// The vote was recorded, and more are needed.
    Counted,
    /// The vote completed the quorum and the approval was carried out.
    Approved,
    /// The vote completed the quorum and the rejection was carried out.
    Rejected,
    /// [`Approver::authorized_to_approve`](crate::Approver::authorized_to_approve), or its disapproval counterpart, said no.
    NotAuthorized,
    /// The change, or the item, is not waiting for a decision: it was decided already, is an audit row or is gone.
    NotPending,
    /// A column changed after the request was made, so approving it would undo that. See
    /// [`Policy::overwrite_conflicts`](crate::Policy::overwrite_conflicts).
    Conflict,
    /// The decision could not be written, such as when the model of the change no longer exists.
    NotApplied,
}

impl Outcome {
    /// Whether the vote or the decision was taken.
    #[must_use]
    pub const fn is_accepted(self) -> bool {
        matches!(self, Self::Counted | Self::Approved | Self::Rejected)
    }

    const fn of_decision(approving: bool) -> Self {
        if approving { Self::Approved } else { Self::Rejected }
    }
}

/// Undoes a whole decision from inside its transaction, so a vote cannot leave a modification half decided. Its caller
/// gets the outcome it carries.
#[derive(Debug, thiserror::Error)]
#[error("The decision was not applied.")]
struct Aborted(Outcome);

fn abort(outcome: Outcome) -> Error {
    Error::Framework(laravel::Error::new(500, Aborted(outcome)))
}

fn aborted(error: &laravel::Error) -> Option<Outcome> {
    error.downcast_ref::<Aborted>().map(|aborted| aborted.0)
}

/// A read a decision rests on. `nested` means it runs inside a caller's transaction, where MySQL's `REPEATABLE READ`
/// answers a plain read from a snapshot that can predate the lock on the change, hiding votes, items and requests committed
/// since: there it has to lock. Outside one the snapshot starts after the change is locked.
fn current<M: Model>(query: db::Builder<M>, nested: bool) -> db::Builder<M> {
    if nested { query.lock_for_update() } else { query }
}

impl Modification {
    /// Whether this row is still waiting for a decision. Anything else, including a direct audit row, cannot take a vote:
    /// applying it again would overwrite whatever changed since.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.flow == Some(Flow::Approval) && self.status == Some(Status::Pending)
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
        Ok(ModificationItem::query()
            .filter(ModificationItem::modification_id.eq(self.id))
            .order_by(ModificationItem::id)
            .get()
            .await?)
    }

    /// The approvals cast on this modification and on its items.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn approvals(&self) -> Result<Vec<Approval>> {
        Ok(Approval::query().filter(Approval::modification_id.eq(self.id) & live()).get().await?)
    }

    /// The disapprovals cast on this modification and on its items.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn disapprovals(&self) -> Result<Vec<Disapproval>> {
        Ok(Disapproval::query().filter(Disapproval::modification_id.eq(self.id) & live()).get().await?)
    }

    /// Approvals still missing (`approvers_remaining`). Votes on items do not count.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn approvers_remaining(&self) -> Result<i64> {
        let cast = Approval::query()
            .filter(Approval::modification_id.eq(self.id) & Approval::modification_item_id.is_null() & live())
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
            .filter(Disapproval::modification_id.eq(self.id) & Disapproval::modification_item_id.is_null() & live())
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
    pub async fn recalculate_status_from_items(&mut self) -> Result<Status> {
        recalculate(self, true).await
    }

    /// Apply a pending change or creation with no vote, and with no authorization check: call it only from code that has
    /// made its own. Skips the votes, not the rules: only a pending change can be forced, a rejected item stays rejected,
    /// and a conflict is still refused. All or nothing.
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn force_approval_update(&mut self) -> Result<Outcome> {
        let status = self.status;
        let approvals = Approvals::resolve().await?;

        match forced_decision(&approvals, self.id).await {
            Ok(outcome) => {
                if let Some(fresh) = self.fresh().await? {
                    *self = fresh;
                }

                Ok(outcome)
            }
            Err(error) => {
                self.status = status;
                match aborted(&error) {
                    Some(outcome) => Ok(outcome),
                    None => Err(error.into()),
                }
            }
        }
    }

    /// [`force_approval_update`](Self::force_approval_update) for a creation, refusing anything else: a query that went
    /// wrong must not apply a change to an existing row under this name.
    ///
    /// # Errors
    ///
    /// [`Error::NotACreation`] when this is not one.
    pub async fn force_approval_create(&mut self) -> Result<Outcome> {
        if !self.is_creation() {
            return Err(Error::NotACreation(self.id));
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

/// A locking read: the row stays as it is until the decision ends, so it cannot vanish between this check and the write.
async fn modifiable_is_missing(approvals: &Approvals, modification: &Modification) -> Result<bool> {
    Ok(modification.modifiable_id.is_some() && modifiable_row(approvals, modification, true).await?.is_none())
}

/// A change to a model on another connection cannot be decided: see [`Error::UnsupportedConnection`].
fn require_decidable(approvals: &Approvals, modification: &Modification) -> Result<()> {
    match handle_of(approvals, modification) {
        Ok(handle) => handle.require_default_connection(),
        // An unregistered model fails where the decision needs it.
        Err(_) => Ok(()),
    }
}

fn handle_of<'a>(approvals: &'a Approvals, modification: &Modification) -> Result<&'a Arc<dyn ModelHandle>> {
    approvals.handle(modification.modifiable_type.as_deref().unwrap_or_default())
}

pub(crate) async fn locked(id: ModificationId) -> Result<Option<Modification>> {
    Ok(Modification::query().filter(Modification::id.eq(id) & live()).lock_for_update().first().await?)
}

/// [`Modification::items`] as a decision reads them.
async fn items_of(modification_id: ModificationId, nested: bool) -> Result<Vec<ModificationItem>> {
    let query = ModificationItem::query().filter(ModificationItem::modification_id.eq(modification_id));
    let mut items = current(query, nested).get().await?;
    // Sorted here: `ORDER BY id` could lead a locking read through every item by primary key.
    items.sort_by_key(|item| item.id);

    Ok(items)
}

async fn recalculate(modification: &mut Modification, nested: bool) -> Result<Status> {
    let statuses: Vec<ItemStatus> =
        items_of(modification.id, nested).await?.into_iter().map(|item| item.status).collect();

    if statuses.is_empty() {
        return Ok(modification.status.unwrap_or(Status::Pending));
    }

    let status = if statuses.contains(&ItemStatus::Pending) {
        Status::Pending
    } else if statuses.iter().all(|s| matches!(s, ItemStatus::Applied | ItemStatus::Approved)) {
        Status::Approved
    } else if statuses.iter().all(|s| *s == ItemStatus::Rejected) {
        Status::Rejected
    } else {
        Status::PartiallyResolved
    };

    store::set_status(modification, status).await?;

    Ok(status)
}

/// Write `diff` to `row`, unless a column changed since the request and the model does not let approvals overwrite that.
async fn write_diff(
    handle: &Arc<dyn ModelHandle>,
    row: &Row,
    diff: &serde_json::Map<String, Json>,
    policy: &Policy,
    config: &Config,
) -> Result<()> {
    let read = |column: &str| row.json(column);

    if !policy.overwrite_conflicts {
        let same = |column: &str, current: &Json, recorded: &Json| {
            row.value(column).is_some_and(|template| same_value(template, current, recorded))
        };
        if diff::conflict(diff, &read, &same, handle.updated_at(), policy, config)?.is_some() {
            return Err(abort(Outcome::Conflict));
        }
    }

    let writes = diff::writes(diff, &read, policy, config)?;

    handle.write(row, writes).await
}

/// Carry out a decision on a modification: write the diff on approval, and close the modification. Votes call this once
/// they reach the required count.
async fn apply_changes(
    approvals: &Approvals,
    handle: &Arc<dyn ModelHandle>,
    row: Option<Row>,
    modification: &mut Modification,
    approved: bool,
    nested: bool,
) -> Result<()> {
    let policy = handle.policy();
    let config = Config::from_app();

    if modification.is_creation() {
        return apply_creation(handle, row, modification, approved).await;
    }

    // Its items are decided one by one: writing the whole diff would apply the rejected ones too.
    let items = items_of(modification.id, nested).await?;
    if !items.is_empty() {
        for mut item in items.into_iter().filter(|item| item.status == ItemStatus::Pending) {
            let row = modifiable_row(approvals, modification, true).await?;
            apply_item(handle, row, modification, &mut item, approved).await?;
        }

        recalculate(modification, nested).await?;

        return Ok(());
    }

    if approved {
        if policy.update_when_approved {
            let row = row.ok_or_else(|| abort(Outcome::NotApplied))?;
            write_diff(handle, &row, &diff_of(modification)?, &policy, &config).await?;
        }

        if policy.delete_when_approved {
            modification.clone().delete().await?;
        } else {
            store::set_status(modification, Status::Approved).await?;
        }
    } else if policy.delete_when_disapproved {
        modification.clone().delete().await?;
    } else {
        store::set_status(modification, Status::Rejected).await?;
    }

    Ok(())
}

fn diff_of(modification: &Modification) -> Result<serde_json::Map<String, Json>> {
    match &modification.modifications {
        Json::Object(diff) => Ok(diff.clone()),
        // An empty diff is `[]`.
        Json::Array(items) if items.is_empty() => Ok(serde_json::Map::new()),
        _ => Err(Error::InvalidData(format!("The diff of modification [{}] is not an object.", modification.id))),
    }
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
        match (row, modification.modifiable_id) {
            (Some(row), _) => {
                let column = handle.draft_column().ok_or_else(|| {
                    Error::InvalidConfiguration("A draft creation is waiting for a model with no draft column.".into())
                })?;
                handle.set_flag(row.key, column, false).await?;
            }
            // A draft whose row is gone must not come back as a new one.
            (None, Some(_)) => return Err(abort(Outcome::NotApplied)),
            (None, None) => {
                let attributes = diff::proposed(&diff_of(modification)?, &Config::from_app())?;
                let id = handle.insert(attributes, modification.occurred_at).await?;
                modification.update().modifiable_id(id).await?;
            }
        }
    } else if let Some(row) = row {
        handle.delete(row.key).await?;
    }

    let (delete, status) = if approved {
        (policy.delete_when_approved, Status::Approved)
    } else {
        (policy.delete_when_disapproved, Status::Rejected)
    };

    if delete {
        modification.clone().delete().await?;
    } else {
        store::set_status(modification, status).await?;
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
        return store::set_item_status(item, ItemStatus::Rejected).await;
    }

    if policy.update_when_approved {
        let config = Config::from_app();
        let row = row.ok_or_else(|| abort(Outcome::NotApplied))?;
        let diff =
            diff::item_to_diff(item.original.as_ref(), item.proposed.as_ref(), &modification.modifications, &config)?;
        write_diff(handle, &row, &diff, &policy, &config).await?;
    }

    let status = if policy.update_when_approved { ItemStatus::Applied } else { ItemStatus::Approved };

    store::set_item_status(item, status).await
}

// A `dyn` future, as for the other decisions: see [`decide_modification`].
fn forced_decision(approvals: &Approvals, id: ModificationId) -> BoxFuture<'_, laravel::Result<Outcome>> {
    Box::pin(async move {
        db::transaction_with_attempts(ATTEMPTS, async |tx| {
            force(approvals, id, tx.level() > 1).await.map_err(Error::into_laravel)
        })
        .await
    })
}

async fn force(approvals: &Approvals, id: ModificationId, nested: bool) -> Result<Outcome> {
    let Some(mut fresh) = locked(id).await? else { return Ok(Outcome::NotPending) };
    if !fresh.is_pending() {
        return Ok(Outcome::NotPending);
    }

    let handle = handle_of(approvals, &fresh)?.clone();
    require_decidable(approvals, &fresh)?;
    let row = modifiable_row(approvals, &fresh, true).await?;

    // A row that is gone cannot be changed. A creation with no row yet is inserted.
    if fresh.modifiable_id.is_some() && row.is_none() {
        return Ok(Outcome::NotApplied);
    }

    let items = items_of(fresh.id, nested).await?;

    if items.is_empty() {
        apply_changes(approvals, &handle, row, &mut fresh, true, nested).await?;

        if locked(id).await?.is_some_and(|m| m.is_pending()) {
            return Err(abort(Outcome::NotApplied));
        }

        return Ok(Outcome::Approved);
    }

    for mut item in items.into_iter().filter(|item| item.status == ItemStatus::Pending) {
        let row = modifiable_row(approvals, &fresh, true).await?;
        apply_item(&handle, row, &fresh, &mut item, true).await?;

        if item.status == ItemStatus::Pending {
            return Err(abort(Outcome::NotApplied));
        }
    }

    recalculate(&mut fresh, nested).await?;

    Ok(Outcome::Approved)
}

/// Cast a vote and return how many approvers now stand on that side of the decision. Each approver holds one vote per
/// decision. The reason is only data: it is not part of the lookup, or voting again with a different one would add a second
/// vote that counted toward the quota.
async fn record_vote(
    actor: &Subject,
    modification_id: ModificationId,
    item_id: Option<ModificationItemId>,
    reason: Option<&str>,
    approving: bool,
    nested: bool,
) -> Result<usize> {
    macro_rules! mine {
        ($model:ident, $type:ident, $id:ident) => {
            $model::query().filter(
                $model::modification_id.eq(modification_id)
                    & match item_id {
                        Some(id) => $model::modification_item_id.eq(id),
                        None => $model::modification_item_id.is_null(),
                    }
                    & $model::$type.eq(actor.morph.as_str())
                    & $model::$id.eq(actor.id)
                    & live(),
            )
        };
    }

    macro_rules! cast {
        ($model:ident, $table:literal, $type:ident, $id:ident, $opposite:ident, $opposite_type:ident, $opposite_id:ident) => {{
            mine!($opposite, $opposite_type, $opposite_id).delete().await?;

            // One vote per approver and decision, which the database holds to as well.
            let key = format!("{modification_id}:{}:{}:{}", item_id.map_or(0, |id| id.0), actor.id, actor.morph);
            let create = async || -> Result<()> {
                // Twice: a vote soft deleted by another writer keeps the key until it is freed here.
                for _ in 0..2 {
                    let cast = db::transaction(async |_tx| {
                        let vote = $model::create()
                            .modification_id(modification_id)
                            .modification_item_id(item_id)
                            .$type(actor.morph.as_str())
                            .$id(actor.id)
                            .reason(reason.map(str::to_owned))
                            .await?;
                        db::table($table)
                            .filter(col("id").eq(vote.id))
                            .update(db::values! { vote_key: key.as_str() })
                            .await?;

                        Ok(())
                    })
                    .await;

                    match cast {
                        Err(error) if db::is_unique_violation(&error) => {
                            db::table($table)
                                .filter(col("vote_key").eq(key.as_str()) & col("deleted_at").is_not_null())
                                .update(db::values! { vote_key: None::<String> })
                                .await?;
                        }
                        other => return Ok(other?),
                    }
                }

                // Cast already: the read that follows finds it.
                Ok(())
            };

            // Not a locking read: on MySQL one that finds nothing locks the gap, and two decisions doing so before they
            // insert deadlock. The read below sets right what an older snapshot gets wrong here.
            if mine!($model, $type, $id).first().await?.is_none() {
                create().await?;
            }

            // By `modification_id` alone, so a locking read stays on that index.
            let votes = current($model::query().filter($model::modification_id.eq(modification_id) & live()), nested)
                .get()
                .await?;
            let mut voters = HashSet::new();
            let mut own = Vec::new();

            for vote in votes.into_iter().filter(|vote| vote.modification_item_id == item_id) {
                if vote.$type == actor.morph && vote.$id == actor.id {
                    own.push(vote.id);
                }
                voters.insert((vote.$type, vote.$id));
            }

            own.sort_unstable();
            match own.split_first() {
                // The snapshot showed a vote that is gone.
                None => {
                    create().await?;
                    voters.insert((actor.morph.clone(), actor.id));
                }
                // The snapshot hid a vote already cast: the first one stays.
                Some((_, repeated)) => {
                    for id in repeated {
                        $model::query().filter($model::id.eq(*id)).delete().await?;
                    }
                }
            }

            voters.len()
        }};
    }

    Ok(if approving {
        cast!(Approval, "approvals", approver_type, approver_id, Disapproval, disapprover_type, disapprover_id)
    } else {
        cast!(Disapproval, "disapprovals", disapprover_type, disapprover_id, Approval, approver_type, approver_id)
    })
}

fn quorum_reached(required: i32, voters: usize) -> bool {
    i64::from(required) <= i64::try_from(voters).unwrap_or(i64::MAX)
}

async fn fresh_item(id: ModificationItemId, nested: bool) -> Result<Option<ModificationItem>> {
    Ok(current(ModificationItem::query().filter(ModificationItem::id.eq(id)), nested).first().await?)
}

/// Vote on one item of `modification`, which the caller holds locked, and say whether the vote completed the item's
/// quorum. The caller recalculates the status of the change once it is done with its items.
async fn cast_item_vote(
    approvals: &Approvals,
    actor: &Subject,
    modification: &mut Modification,
    item_id: ModificationItemId,
    reason: Option<&str>,
    approving: bool,
    nested: bool,
) -> Result<bool> {
    let voters = record_vote(actor, modification.id, Some(item_id), reason, approving, nested).await?;

    let mut item = fresh_item(item_id, nested).await?.ok_or_else(|| abort(Outcome::NotApplied))?;
    let reached = quorum_reached(if approving { item.approvers_required } else { item.disapprovers_required }, voters);

    if reached {
        let handle = handle_of(approvals, modification)?.clone();
        let row = modifiable_row(approvals, modification, true).await?;
        apply_item(&handle, row, modification, &mut item, approving).await?;

        if item.status == ItemStatus::Pending {
            return Err(abort(Outcome::NotApplied));
        }
    }

    Ok(reached)
}

/// What an approver's methods say about the stored change once it is locked: what the caller passed in may be stale, or
/// say whatever gets it through.
pub(crate) type Authorize<'a> = dyn Fn(&Modification) -> bool + Send + Sync + 'a;

// The decisions return a `dyn` future on purpose: the crate that awaits one would otherwise have to lay out the whole
// transaction, which is deeper than the compiler of the declared MSRV goes.
pub(crate) fn decide_modification<'a>(
    actor: Subject,
    id: ModificationId,
    reason: Option<&'a str>,
    approving: bool,
    authorized: &'a Authorize<'a>,
) -> BoxFuture<'a, Result<Outcome>> {
    Box::pin(async move { modification_decision(&actor, id, reason, approving, authorized).await })
}

async fn modification_decision(
    actor: &Subject,
    id: ModificationId,
    reason: Option<&str>,
    approving: bool,
    authorized: &Authorize<'_>,
) -> Result<Outcome> {
    let approvals = Approvals::resolve().await?;

    // The vote and its effect share a transaction, and the row is locked and read again inside it: a failed write leaves no
    // vote behind, and two approvers cannot both decide the same change.
    let result = db::transaction_with_attempts(ATTEMPTS, async |tx| {
        let nested = tx.level() > 1;
        let decided = async {
            let Some(mut locked) = locked(id).await? else { return Ok(Outcome::NotPending) };

            // Authorization first: someone with no say learns nothing else about the change.
            if !authorized(&locked) {
                return Ok(Outcome::NotAuthorized);
            }
            if !locked.is_pending() {
                return Ok(Outcome::NotPending);
            }
            require_decidable(&approvals, &locked)?;
            if approving && modifiable_is_missing(&approvals, &locked).await? {
                return Ok(Outcome::NotApplied);
            }

            let items = items_of(id, nested).await?;
            if !items.is_empty() {
                let mut complete = true;
                for item in items.into_iter().filter(|item| item.status == ItemStatus::Pending) {
                    complete &=
                        cast_item_vote(&approvals, actor, &mut locked, item.id, reason, approving, nested).await?;
                }
                recalculate(&mut locked, nested).await?;

                return Ok(if complete { Outcome::of_decision(approving) } else { Outcome::Counted });
            }

            let voters = record_vote(actor, id, None, reason, approving, nested).await?;
            let required = if approving { locked.approvers_required } else { locked.disapprovers_required };

            if !quorum_reached(required, voters) {
                return Ok(Outcome::Counted);
            }

            let handle = handle_of(&approvals, &locked)?.clone();
            let row = modifiable_row(&approvals, &locked, true).await?;
            apply_changes(&approvals, &handle, row, &mut locked, approving, nested).await?;

            if self::locked(id).await?.is_some_and(|m| m.is_pending()) {
                return Err(abort(Outcome::NotApplied));
            }

            Ok(Outcome::of_decision(approving))
        };

        decided.await.map_err(Error::into_laravel)
    })
    .await;

    settle(result)
}

pub(crate) fn decide_item<'a>(
    actor: Subject,
    item: &'a ModificationItem,
    reason: Option<&'a str>,
    approving: bool,
    authorized: &'a Authorize<'a>,
) -> BoxFuture<'a, Result<Outcome>> {
    Box::pin(async move { item_decision(&actor, item, reason, approving, authorized).await })
}

async fn item_decision(
    actor: &Subject,
    item: &ModificationItem,
    reason: Option<&str>,
    approving: bool,
    authorized: &Authorize<'_>,
) -> Result<Outcome> {
    let approvals = Approvals::resolve().await?;
    // `modification_id` is only what the caller says: it picks the row to lock first, and the stored item has to agree.
    let (item_id, modification_id) = (item.id, item.modification_id);

    let result = db::transaction_with_attempts(ATTEMPTS, async |tx| {
        let nested = tx.level() > 1;
        let decided = async {
            let Some(mut locked) = locked(modification_id).await? else { return Ok(Outcome::NotPending) };
            let Some(fresh) = fresh_item(item_id, nested).await? else { return Ok(Outcome::NotPending) };

            // An item of another change: the caller picked which change to be authorized against.
            if fresh.modification_id != locked.id {
                return Ok(Outcome::NotPending);
            }
            if !authorized(&locked) {
                return Ok(Outcome::NotAuthorized);
            }
            if !locked.is_pending() || fresh.status != ItemStatus::Pending {
                return Ok(Outcome::NotPending);
            }
            require_decidable(&approvals, &locked)?;
            if approving && modifiable_is_missing(&approvals, &locked).await? {
                return Ok(Outcome::NotApplied);
            }

            let complete = cast_item_vote(&approvals, actor, &mut locked, item_id, reason, approving, nested).await?;
            recalculate(&mut locked, nested).await?;

            Ok(if complete { Outcome::of_decision(approving) } else { Outcome::Counted })
        };

        decided.await.map_err(Error::into_laravel)
    })
    .await;

    settle(result)
}

fn settle(result: laravel::Result<Outcome>) -> Result<Outcome> {
    match result {
        Ok(outcome) => Ok(outcome),
        Err(error) => match aborted(&error) {
            Some(outcome) => Ok(outcome),
            None => Err(error.into()),
        },
    }
}
