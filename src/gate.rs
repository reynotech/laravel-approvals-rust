//! The gate: holding a change behind a pending [`Modification`], recording a direct one, and gating a creation.

use laravel::db;
use laravel::model::{Changes, Model, Updated};
use serde_json::{Map, Value as Json};

use crate::approvable::{Approvable, Attributes, Dirty, GatesCreation};
use crate::diff::{self, Col, Kind, Write};
use crate::json::value_to_json;
use crate::models::{Modification, ModificationItem};
use crate::store::{self, New};
use crate::subject::key_to_i64;
use crate::{Approvals, Config, CreationMode, Error, Result, Subject, options};

/// What a creation sent through [`create`] did.
#[derive(Debug, Clone)]
pub enum Created {
    /// The row was inserted, with this key. A direct creation is not audited.
    Row(i64),
    /// The creation is held. In deferred mode `modifiable_id` is still `None`; in draft mode it is the key of the hidden row.
    Held(Modification),
}

/// The columns of `model` as an update sees them: the value each has now, and the one it had before.
fn columns<M: Model>(model: &M, changes: &Changes<M>) -> Result<Vec<Col>> {
    M::META
        .columns
        .iter()
        .map(|field| {
            let new = value_to_json(&(field.value)(model))?;
            let old = match changes.iter().find(|change| change.column == field.name) {
                Some(change) => value_to_json(&change.old)?,
                None => new.clone(),
            };

            Ok(Col { name: field.name.to_owned(), kind: kind_of(&(field.value)(model)), old, new })
        })
        .collect()
}

fn kind_of(value: &laravel::db::Value<'_>) -> Kind {
    match value {
        laravel::db::Value::Json(_) => Kind::Json,
        laravel::db::Value::Binary(_) => Kind::Binary,
        laravel::db::Value::Date(_) => Kind::Date,
        _ => Kind::Plain,
    }
}

fn dirty_of(cols: &[Col]) -> Dirty {
    Dirty(cols.iter().filter(|col| col.dirty()).map(|col| (col.name.clone(), col.old.clone(), col.new.clone())).collect())
}

fn updated_at<M: Model>() -> Option<&'static str> {
    M::META.updated_at.map(|stamp| stamp.name)
}

/// Run an update through the gate. Call it from the model's `Hooks::updating`.
///
/// When the model's rules say the change needs approval ([`Approvable::requires_approval_when`], or the
/// [`Options::requires_approval`](crate::Options::requires_approval) callback of the current [`scope`](crate::scope)), the change is stored as a pending
/// [`Modification`] and the hook returns [`Error::Held`]: nothing is written, and the model keeps the values it had. Use
/// [`held`](crate::held) on the result of the save to tell it from a failure. Otherwise the save goes on, and its audit
/// row is written once it went through, by [`audit_listener`](crate::audit_listener).
///
/// The held change is written in its own transaction, which an enclosing transaction would roll back when the error
/// propagates: handle [`Error::Held`] inside it, or send the save outside.
///
/// # Errors
///
/// [`Error::Held`] when the change was held, and the database's errors.
pub async fn gate<M: Approvable>(model: &mut M, changes: &Changes<M>) -> laravel::Result<()> {
    match gate_update(model, changes).await {
        Err(held @ Error::Held(_)) => {
            // A held change lives in its modification, not on the model. Left on the instance it would be read as the row's
            // value, and a later save of the same instance could carry it along.
            forget_held_changes(model).await.map_err(Error::into_laravel)?;
            Err(held.into_laravel())
        }
        other => other.map_err(Error::into_laravel),
    }
}

/// The instance as the row has it, as PHP resets a model to its original attributes once its change is held.
async fn forget_held_changes<M: Model>(model: &mut M) -> Result<()> {
    let key = M::META.key.get(model).clone();

    if let Some(row) = laravel::model::__query::<M>().filter(M::META.key.eq(key)).first().await? {
        *model = row;
    }

    Ok(())
}

async fn gate_update<M: Approvable>(model: &M, changes: &Changes<M>) -> Result<()> {
    // These cover this save only, whichever path it takes.
    let (forced, force_modification, meta) = options::update(|state| {
        (
            std::mem::take(&mut state.options.force_approval_update),
            std::mem::take(&mut state.options.force_modification),
            state.options.meta.take(),
        )
    })
    .unwrap_or_default();

    let cols = columns(model, changes)?;
    let dirty = dirty_of(&cols);
    let options = options::current();

    if !forced {
        let by_callback = options.requires_approval.as_ref().is_some_and(|callback| callback(&dirty));

        if by_callback || model.requires_approval_when(&dirty) {
            return match capture_save(model, &cols, &dirty, force_modification, meta, &options).await? {
                Some(modification) => Err(Error::Held(Box::new(modification))),
                None => Ok(()),
            };
        }
    }

    // The audit row of a direct save is written once the save went through.
    options::update(|state| state.pending_audit = Some(crate::options::PendingAudit { force_modification, meta }));

    Ok(())
}

fn untracked<M: Approvable>() -> Vec<String> {
    M::policy()
        .no_track_modification
        .into_iter()
        .map(str::to_owned)
        .chain(updated_at::<M>().map(str::to_owned))
        .collect()
}

async fn capture_save<M: Approvable>(
    model: &M,
    cols: &[Col],
    dirty: &Dirty,
    force_modification: bool,
    meta: Option<Json>,
    options: &options::Options,
) -> Result<Option<Modification>> {
    let id = key_to_i64::<M>(M::META.key.get(model))?;
    let policy = M::policy();
    let config = Config::from_app();

    // Nothing to decide (no changes, a touch(), only untracked columns): save it as usual instead of blocking it behind a
    // pending row that could never write anything. Unless the caller forced the request.
    let untracked = untracked::<M>();
    if !force_modification && dirty.keys().all(|key| untracked.iter().any(|u| u == key)) {
        return Ok(None);
    }

    let diff = diff::build(&diff::Build {
        cols,
        policy: &policy,
        updated_at: updated_at::<M>(),
        for_approval: true,
        full_save: options.full_save || options.full_save_only_update,
        only_in_update: options.full_save_only_update,
        config: &config,
    });

    // Dirty to the model, the same to us. Held, it could never write anything.
    if diff.is_empty() && !force_modification {
        return Ok(None);
    }

    let changed: Vec<String> = diff.keys().filter(|key| dirty.has(key)).cloned().collect();
    let groups = resolve_groups(model, &diff, &changed);
    let approvals = Approvals::resolve().await?;
    let handle = approvals.handle(M::META.morph)?.clone();

    // Requests for one row wait for each other, or the same change sent twice at once would find nothing pending both
    // times and be held twice.
    let modification = db::transaction(async |_tx| {
        handle.load(id, true).await.map_err(Error::into_laravel)?;
        hold_change::<M>(id, diff.clone(), groups.clone(), meta.clone(), options).await.map_err(Error::into_laravel)
    })
    .await?;

    Ok(Some(modification))
}

/// The held row itself, or the one already waiting with the same change.
async fn hold_change<M: Approvable>(
    id: i64,
    diff: Map<String, Json>,
    groups: Vec<(String, Vec<String>)>,
    meta: Option<Json>,
    options: &options::Options,
) -> Result<Modification> {
    let md5 = crate::json::diff_md5(&Json::Object(diff.clone()));

    let pending = Modification::query()
        .filter(
            Modification::modifiable_type.eq(M::META.morph)
                & Modification::modifiable_id.eq(id)
                & Modification::flow.eq(Modification::FLOW_APPROVAL)
                & Modification::status.eq(Modification::STATUS_PENDING)
                & Modification::md5.eq(md5.as_str()),
        )
        .first()
        .await?;

    // The same change is already waiting for approval: do not duplicate or rewrite it. The original request wins.
    if let Some(pending) = pending {
        options::set_last(&pending);
        return Ok(pending);
    }

    let policy = M::policy();
    let mut new = New::new(Modification::FLOW_APPROVAL, Modification::STATUS_PENDING, diff.clone());
    new.approvers_required = policy.approvers_required;
    new.disapprovers_required = policy.disapprovers_required;
    new.operation_id = options.operation_id.clone();
    new.modifiable_type = Some(M::META.morph.to_owned());
    new.modifiable_id = Some(id);
    new.meta = store::meta_of(meta);

    let modification = store::insert(new).await?;

    if !groups.is_empty() {
        create_items(&modification, &groups, &diff, &policy).await?;
    }

    options::set_last(&modification);

    Ok(modification)
}

/// Splits the field groups declared by `approvable_item_groups` into the ones that actually changed in this diff.
fn resolve_groups<M: Approvable>(model: &M, diff: &Map<String, Json>, changed: &[String]) -> Vec<(String, Vec<String>)> {
    let _ = diff;
    let resolved: Vec<(String, Vec<String>)> = model
        .approvable_item_groups(changed)
        .into_iter()
        .map(|(key, fields)| (key, fields.into_iter().filter(|field| changed.contains(field)).collect::<Vec<_>>()))
        .filter(|(_, fields)| !fields.is_empty())
        .collect();

    if resolved.is_empty() {
        return resolved;
    }

    // A Modification with items is decided only through them, so a field outside every group needs its own item or
    // approving would mark it approved without ever writing it.
    let ungrouped: Vec<String> =
        changed.iter().filter(|field| !resolved.iter().any(|(_, fields)| fields.contains(field))).cloned().collect();

    let mut resolved = resolved;
    if !ungrouped.is_empty() {
        resolved.push((ModificationItem::KEY_UNGROUPED.to_owned(), ungrouped));
    }

    resolved
}

async fn create_items(
    modification: &Modification,
    groups: &[(String, Vec<String>)],
    diff: &Map<String, Json>,
    policy: &crate::Policy,
) -> Result<()> {
    let keys = &Config::from_app().diff_keys;

    for (key, fields) in groups {
        let (mut original, mut proposed) = (Map::new(), Map::new());

        for field in fields {
            let Some(row) = diff.get(field).and_then(Json::as_object) else { continue };
            original.insert(field.clone(), row.get(&keys.original).cloned().unwrap_or(Json::Null));
            proposed.insert(field.clone(), row.get(&keys.modified).cloned().unwrap_or(Json::Null));
        }

        ModificationItem::create()
            .modification_id(modification.id)
            .key(key.as_str())
            .original(Json::Object(original))
            .proposed(Json::Object(proposed))
            .status("pending")
            .approvers_required(policy.approvers_required)
            .disapprovers_required(policy.disapprovers_required)
            .await?;
    }

    Ok(())
}

/// The listener that writes the audit row of a direct save, once the save went through. Register it for each model with
/// [`ApprovalsBuilder::model`](crate::ApprovalsBuilder::model), which does it for you.
///
/// An update that changes nothing but `updated_at` makes no row.
///
/// # Errors
///
/// The database's errors.
pub async fn audit_listener<M: Approvable>(event: &Updated<M>) -> laravel::Result<()> {
    audit_updated::<M>(event).await.map_err(Error::into_laravel)
}

async fn audit_updated<M: Approvable>(event: &Updated<M>) -> Result<()> {
    let options = options::current();
    let pending = options::update(|state| state.pending_audit.take()).flatten().unwrap_or_default();

    if options.no_save_modifications {
        return Ok(());
    }

    let cols = columns(&event.model, &event.changes)?;
    let policy = M::policy();
    let config = Config::from_app();

    // The timestamp the framework maintains is not part of what the caller changed.
    let cols: Vec<Col> = cols
        .into_iter()
        .map(|col| if updated_at::<M>() == Some(col.name.as_str()) { Col { old: col.new.clone(), ..col } } else { col })
        .collect();

    let diff = diff::build(&diff::Build {
        cols: &cols,
        policy: &policy,
        updated_at: updated_at::<M>(),
        for_approval: false,
        full_save: options.full_save || options.full_save_only_update,
        only_in_update: options.full_save_only_update,
        config: &config,
    });

    if diff.is_empty() && !pending.force_modification {
        return Ok(());
    }

    let id = key_to_i64::<M>(M::META.key.get(&event.model))?;
    let mut new = New::new(Modification::FLOW_DIRECT, Modification::STATUS_APPLIED, diff);
    new.operation_id = options.operation_id.clone();
    new.modifiable_type = Some(M::META.morph.to_owned());
    new.modifiable_id = Some(id);
    new.meta = store::meta_of(pending.meta);

    let modification = store::insert(new).await?;
    options::set_last(&modification);

    Ok(())
}

/// An entry of [`record_modification`]: `{"key": "attachments.contract", "original": null, "proposed": [...]}`.
#[derive(Debug, Clone, Default)]
pub struct RecordedItem {
    /// The key of the diff row, which need not be a column.
    pub key: String,
    /// What it was.
    pub original: Json,
    /// What it became.
    pub proposed: Json,
}

/// Explicit history for events that do not go through `Hooks::updating` (creation, deletion, attachments, signatures, calls
/// to external integrations). Always recorded as an applied, direct [`Modification`]: it documents something that already
/// happened, it does not gate anything. It runs inside whatever transaction the caller is already in.
///
/// # Errors
///
/// The database's errors.
pub async fn record_modification(
    modifiable: &Subject,
    event_type: &str,
    items: Vec<RecordedItem>,
    context: Option<Json>,
    operation_id: Option<String>,
    occurred_at: Option<laravel::time::Timestamp>,
) -> Result<Modification> {
    let keys = Config::from_app().diff_keys;
    let diff: Map<String, Json> = items
        .into_iter()
        .map(|item| {
            let mut row = Map::new();
            row.insert(keys.original.clone(), item.original);
            row.insert(keys.modified.clone(), item.proposed);
            (item.key, Json::Object(row))
        })
        .collect();

    let mut new = New::new(Modification::FLOW_DIRECT, Modification::STATUS_APPLIED, diff);
    new.event_type = Some(event_type.to_owned());
    new.context = context;
    new.operation_id = operation_id.or_else(|| options::current().operation_id);
    new.occurred_at = occurred_at;
    new.modifiable_type = Some(modifiable.morph.clone());
    new.modifiable_id = Some(modifiable.id);
    new.meta = store::meta_of(options::update(|state| state.options.meta.take()).flatten());

    let modification = store::insert(new).await?;
    options::set_last(&modification);

    Ok(modification)
}

/// Create a row of a model whose creation can need approval, with these attributes.
///
/// When [`GatesCreation::requires_approval_on_create`] says so, the creation is held according to
/// [`GatesCreation::approval_creation_mode`]: in deferred mode nothing is inserted until it is approved, in draft mode the
/// row is inserted at once with its draft column set, and hidden by [`not_draft`](crate::not_draft) until approved. A
/// second request with the same attributes while one is pending returns that one. Otherwise the row is inserted.
///
/// # Errors
///
/// The database's errors, and an error when the model is not registered with [`Approvals`].
pub async fn create<M: GatesCreation>(mut attributes: Attributes) -> Result<Created> {
    let approvals = Approvals::resolve().await?;
    let handle = approvals.handle(M::META.morph)?.clone();
    let config = Config::from_app();

    let forced = options::update(|state| std::mem::take(&mut state.options.force_approval_update)).unwrap_or(false);
    let meta = options::update(|state| state.options.meta.take()).flatten();
    let draft_column = M::approval_draft_column();

    // A new row is not a draft until this save says so.
    attributes.remove(&draft_column);

    let writes = |attributes: &Attributes| {
        attributes.iter().map(|(column, value)| Write { column: column.clone(), value: value.clone(), stored: false }).collect::<Vec<_>>()
    };

    if forced || !M::requires_approval_on_create(&attributes) {
        return Ok(Created::Row(handle.insert(writes(&attributes), None).await?));
    }

    let mode = M::approval_creation_mode();
    let policy = M::policy();
    let diff = diff::creation(&attributes, &config);
    let md5 = crate::json::diff_md5(&Json::Object(diff.clone()));

    if mode == CreationMode::Deferred {
        let pending = Modification::query()
            .filter(
                Modification::modifiable_type.eq(M::META.morph)
                    & Modification::modifiable_id.is_null()
                    & Modification::flow.eq(Modification::FLOW_APPROVAL)
                    & Modification::status.eq(Modification::STATUS_PENDING)
                    & Modification::md5.eq(md5.as_str()),
            )
            .first()
            .await?;

        if let Some(pending) = pending {
            options::set_last(&pending);
            return Ok(Created::Held(pending));
        }
    }

    let options = options::current();
    let mut new = New::new(Modification::FLOW_APPROVAL, Modification::STATUS_PENDING, diff);
    new.approvers_required = policy.approvers_required;
    new.disapprovers_required = policy.disapprovers_required;
    new.operation_id = options.operation_id;
    new.modifiable_type = Some(M::META.morph.to_owned());
    new.is_update = false;
    new.meta = store::meta_of(meta);

    let modification = match mode {
        CreationMode::Deferred => store::insert(new).await?,
        CreationMode::Draft => {
            db::transaction(async |_tx| {
                let mut hidden = writes(&attributes);
                hidden.push(Write { column: draft_column.clone(), value: Json::Bool(true), stored: false });
                let id = handle.insert(hidden, None).await.map_err(Error::into_laravel)?;
                new.modifiable_id = Some(id);

                store::insert(new.clone()).await.map_err(Error::into_laravel)
            })
            .await?
        }
    };

    options::set_last(&modification);

    Ok(Created::Held(modification))
}

/// Every creation recorded for the model, decided or not.
///
/// # Errors
///
/// The database's errors.
pub async fn creations<M: Model>() -> Result<Vec<Modification>> {
    Ok(Modification::query().filter(Modification::modifiable_type.eq(M::META.morph) & Modification::is_update.eq(false)).get().await?)
}

/// Creations of the model still waiting for a decision. In deferred mode this is the only way to reach them, since there is
/// no row yet to ask for its modifications.
///
/// # Errors
///
/// The database's errors.
pub async fn pending_creations<M: Model>() -> Result<Vec<Modification>> {
    Ok(Modification::query()
        .filter(
            Modification::modifiable_type.eq(M::META.morph)
                & Modification::is_update.eq(false)
                & Modification::flow.eq(Modification::FLOW_APPROVAL)
                & Modification::status.eq(Modification::STATUS_PENDING),
        )
        .get()
        .await?)
}

/// The modifications recorded for a row.
///
/// # Errors
///
/// The database's errors.
pub async fn modifications_of(modifiable: &Subject) -> Result<Vec<Modification>> {
    Ok(Modification::query()
        .filter(Modification::modifiable_type.eq(modifiable.morph.as_str()) & Modification::modifiable_id.eq(modifiable.id))
        .get()
        .await?)
}

/// The condition that hides the rows of a model in draft mode that wait for their creation to be approved
/// (`ApprovalDraftScope`). laravel-rust has no global scopes: add it to the model's queries.
#[must_use]
pub fn not_draft<M: GatesCreation>() -> db::Condition {
    // Only a model holding creations as drafts hides them: another has no such column to look at, so this matches every row.
    if M::approval_creation_mode() == CreationMode::Draft {
        db::col(format!("{}.{}", M::META.table, M::approval_draft_column())).eq(false)
    } else {
        db::col(format!("{}.{}", M::META.table, M::META.key.name())).is_not_null()
    }
}

/// The rows of a model in draft mode that wait for their creation to be approved (`onlyApprovalDrafts`).
#[must_use]
pub fn only_drafts<M: GatesCreation>() -> db::Condition {
    db::col(format!("{}.{}", M::META.table, M::approval_draft_column())).eq(true)
}

/// What [`force_modification`] did.
#[derive(Debug, Clone)]
pub enum Forced {
    /// The gate held the request: a pending [`Modification`] with an empty diff.
    Held(Modification),
    /// The gate let it through: an applied audit [`Modification`] with an empty diff.
    Recorded(Modification),
}

/// Make a [`Modification`] for a model even though nothing changed, to record or decide something outside the columns: an
/// applied audit row, or a pending request if the gate holds it (`forceModification`).
///
/// An update that changes nothing never reaches `Hooks::updating`, so this is the call for it; a forced save that does
/// change something goes through the hook, with [`Options::force_modification`](crate::Options::force_modification). Every empty diff matches, so a second
/// request while one is pending returns that one and drops its meta.
///
/// # Errors
///
/// The database's errors.
pub async fn force_modification<M: Approvable>(model: &M) -> Result<Forced> {
    let meta = options::update(|state| {
        state.options.force_modification = false;
        state.options.meta.take()
    })
    .flatten();
    let options = options::current();

    let cols: Vec<Col> = M::META
        .columns
        .iter()
        .map(|field| {
            let value = value_to_json(&(field.value)(model))?;
            Ok(Col { name: field.name.to_owned(), kind: kind_of(&(field.value)(model)), old: value.clone(), new: value })
        })
        .collect::<Result<_>>()?;
    let dirty = Dirty::default();

    let gated = options.requires_approval.as_ref().is_some_and(|callback| callback(&dirty)) || model.requires_approval_when(&dirty);

    if gated {
        if let Some(held) = capture_save(model, &cols, &dirty, true, meta.clone(), &options).await? {
            return Ok(Forced::Held(held));
        }
    }

    let mut new = New::new(Modification::FLOW_DIRECT, Modification::STATUS_APPLIED, Map::new());
    new.operation_id = options.operation_id.clone();
    new.modifiable_type = Some(M::META.morph.to_owned());
    new.modifiable_id = Some(key_to_i64::<M>(M::META.key.get(model))?);
    new.meta = store::meta_of(meta);

    let modification = store::insert(new).await?;
    options::set_last(&modification);

    Ok(Forced::Recorded(modification))
}
