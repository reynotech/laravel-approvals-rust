use std::future::Future;
use std::sync::{Arc, Mutex};

use serde_json::Value as Json;

use crate::{Dirty, Modification, Subject};

type ApprovalRule = Arc<dyn Fn(&Dirty) -> bool + Send + Sync>;

/// What the PHP trait keeps on the model instance between calls (`withModificationMeta()`, `forceModification()`,
/// `withOperationId()`, `requiresApproval()`..), here for the saves made inside [`scope`].
///
/// A typed laravel-rust model has no room for it, so it travels with the task instead. These apply to every save of the
/// scope; [`next_save`](Self::next_save) holds those that cover one save only.
#[derive(Clone, Default)]
pub struct Options {
    /// Tag the [`Modification`]s with a shared `operation_id` (`withOperationId`).
    pub operation_id: Option<String>,
    /// Record the full attribute set instead of only the changed attributes (`withFullSaveModification`).
    pub full_save: bool,
    /// Record the full attribute set, but only when an attribute changed (`withFullSaveOnlyUpdateModification`).
    pub full_save_only_update: bool,
    /// Stop recording audit rows for direct saves (`noSaveModifications`).
    pub no_save_modifications: bool,
    /// Who is recorded as the author of the change (`modifier()`, `auth()->user()` in PHP).
    pub modifier: Option<Subject>,
    /// Hold every save of the scope for which this returns true (`requiresApproval($callback)`). It receives the dirty
    /// attributes. When it returns false, [`Approvable::requires_approval_when`](crate::Approvable) still decides.
    pub requires_approval: Option<ApprovalRule>,
    /// Let a save be held inside a transaction the caller opened. The request is part of that transaction: it is lost if
    /// [`Error::Held`](crate::Error::Held) rolls it back, so handle the error inside and commit. Without this, such a save
    /// fails with [`Error::HeldInTransaction`](crate::Error::HeldInTransaction).
    pub allow_held_in_transaction: bool,
    /// Settings the first save that reads them uses up.
    pub next_save: NextSave,
}

/// The [`Options`] that cover one save only.
#[derive(Debug, Clone, Default)]
pub struct NextSave {
    /// Attach `meta` to the [`Modification`] the save produces. A save that makes none uses it up.
    pub meta: Option<Json>,
    /// Make a save of an existing model produce a [`Modification`] even if nothing changed (`forceModification`).
    pub force_modification: bool,
    /// Skip the approval gate (`setForcedApprovalUpdate`).
    pub force_approval_update: bool,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Options")
            .field("operation_id", &self.operation_id)
            .field("full_save", &self.full_save)
            .field("full_save_only_update", &self.full_save_only_update)
            .field("no_save_modifications", &self.no_save_modifications)
            .field("modifier", &self.modifier)
            .field("requires_approval", &self.requires_approval.is_some())
            .field("allow_held_in_transaction", &self.allow_held_in_transaction)
            .field("next_save", &self.next_save)
            .finish()
    }
}

/// The row a save writes: the model's morph name and its key.
pub(crate) type SavedRow = (&'static str, String);

/// What the gate leaves for the audit listener of the same save.
#[derive(Default)]
pub(crate) struct PendingAudit {
    pub(crate) force_modification: bool,
    pub(crate) meta: Option<Json>,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) options: Options,
    pub(crate) last_modification: Option<Modification>,
    /// By row, so saves that run together in one scope do not take each other's.
    pub(crate) pending_audits: Vec<(SavedRow, PendingAudit)>,
}

tokio::task_local! {
    static STATE: Arc<Mutex<State>>;
}

/// What a [`scope`] returns: the value of its future, and the last [`Modification`] its saves created or matched
/// (`getLastModification`).
#[derive(Debug)]
pub struct Scoped<T> {
    /// The value the future returned.
    pub value: T,
    /// The last [`Modification`] created or matched inside the scope. A save that creates none leaves it as it was.
    pub last_modification: Option<Modification>,
}

/// Run `future` with `options` for the saves it makes.
///
/// ```ignore
/// let scoped = approvals::scope(
///     Options { next_save: NextSave { meta: Some(json!({"reason": "typo"})), ..Default::default() }, ..Default::default() },
///     async { held(update!(client { billing_address: "x" }).await) },
/// ).await;
/// ```
pub async fn scope<F: Future>(options: Options, future: F) -> Scoped<F::Output> {
    let state = Arc::new(Mutex::new(State { options, ..State::default() }));
    let value = STATE.scope(Arc::clone(&state), future).await;
    let last_modification = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last_modification.take();

    Scoped { value, last_modification }
}

pub(crate) fn read<T>(read: impl FnOnce(&Options) -> T) -> Option<T> {
    STATE.try_with(|state| read(&state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).options)).ok()
}

pub(crate) fn update<T>(update: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.try_with(|state| update(&mut state.lock().unwrap_or_else(std::sync::PoisonError::into_inner))).ok()
}

pub(crate) fn current() -> Options {
    read(Clone::clone).unwrap_or_default()
}

pub(crate) fn set_last(modification: &Modification) {
    update(|state| state.last_modification = Some(modification.clone()));
}

/// The last [`Modification`] created or matched by a save inside the current [`scope`], or `None` outside one.
#[must_use]
pub fn last_modification() -> Option<Modification> {
    read_state(|state| state.last_modification.clone()).flatten()
}

fn read_state<T>(read: impl FnOnce(&State) -> T) -> Option<T> {
    STATE.try_with(|state| read(&state.lock().unwrap_or_else(std::sync::PoisonError::into_inner))).ok()
}
