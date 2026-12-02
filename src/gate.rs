//! The gate: holding a change behind a pending [`Modification`], recording a direct one, and gating a creation.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::BoxFuture;
use laravel::db;
use laravel::model::{Changes, CreateBuilder, Model, Updated};
use serde_json::{Map, Value as Json};

use crate::approvable::{Approvable, Dirty, GatesCreation};
use crate::decide::locked;
use crate::diff::{self, Col, Kind};
use crate::json::{declared_scale, value_to_json, with_scale};
use crate::models::{Flow, ItemStatus, Modification, ModificationItem, Status};
use crate::registry::{input_from, model_driver, require_default_connection, table_columns};
use crate::store::{self, ATTEMPTS, NewModification};
use crate::subject::key_to_i64;
use crate::{Approvals, Config, CreationMode, Error, NextSave, Result, Subject, options};

/// What a creation sent through [`create`] did.
#[derive(Debug, Clone)]
// Boxing `Held` would change the public API for a value made once per creation.
#[allow(clippy::large_enum_variant)]
pub enum Created {
    /// The row was inserted, with this key. A direct creation is not audited.
    Row(i64),
    /// The creation is held. In deferred mode `modifiable_id` is still `None`; in draft mode it is the key of the hidden row.
    Held(Modification),
}

/// The columns of `model` as an update sees them: the value each has now, and the one it had before. Without `changes`,
/// every column is as it was.
async fn columns<M: Model>(model: &M, changes: Option<&Changes<M>>) -> Result<Vec<Col>> {
    let mut decimals = Vec::new();
    let mut cols = Vec::new();

    for field in M::META.columns {
        let value = (field.value)(model);
        let new = value_to_json(&value)?;
        let old = match changes.and_then(|changes| changes.iter().find(|change| change.column == field.name)) {
            Some(change) => value_to_json(&change.old)?,
            None => new.clone(),
        };

        if matches!(value, laravel::db::Value::Decimal(_)) {
            decimals.push(field.name);
        }
        cols.push(Col { name: field.name.to_owned(), kind: kind_of(&value), old, new });
    }

    // MySQL returns a decimal with the scale of its column already, and SQLite declares none: only PostgreSQL is asked.
    if !decimals.is_empty() && model_driver::<M>()? == db::Driver::Postgres {
        for declared in table_columns::<M>().await? {
            let Some(scale) = declared_scale(&declared.type_name) else { continue };
            for col in cols.iter_mut().filter(|col| col.name == declared.name && decimals.contains(&col.name.as_str()))
            {
                for value in [&mut col.old, &mut col.new] {
                    if let Json::String(text) = value {
                        *text = with_scale(text, scale);
                    }
                }
            }
        }
    }

    Ok(cols)
}

fn kind_of(value: &laravel::db::Value<'_>) -> Kind {
    match value {
        laravel::db::Value::Json(_) => Kind::Json,
        laravel::db::Value::Binary(_) => Kind::Binary,
        laravel::db::Value::Date(_) => Kind::Date,
        _ => Kind::Plain,
    }
}

fn saved_row<M: Model>(model: &M) -> options::SavedRow {
    (M::META.morph, serde_json::to_value(M::META.key.get(model)).unwrap_or_default().to_string())
}

fn dirty_of(cols: &[Col]) -> Dirty {
    Dirty(
        cols.iter().filter(|col| col.dirty()).map(|col| (col.name.clone(), col.old.clone(), col.new.clone())).collect(),
    )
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
/// The held change is written in its own transaction. Inside a transaction the caller opened it would be rolled back when
/// the error propagates, so such a save is refused unless
/// [`Options::allow_held_in_transaction`](crate::Options::allow_held_in_transaction) is set.
///
/// # Errors
///
/// [`Error::Held`] when the change was held, [`Error::HeldInTransaction`] when it was refused, and the database's errors.
pub async fn gate<M: Approvable>(model: &mut M, changes: &Changes<M>) -> laravel::Result<()> {
    match gate_update(model, changes).await {
        Err(held @ (Error::Held(_) | Error::HeldInTransaction(_))) => {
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
    let NextSave { force_approval_update: forced, force_modification, meta } =
        options::update(|state| std::mem::take(&mut state.options.next_save)).unwrap_or_default();

    let cols = columns(model, Some(changes)).await?;
    let dirty = dirty_of(&cols);
    let options = options::current();

    if !forced {
        let by_callback = options.requires_approval.as_ref().is_some_and(|callback| callback(&dirty));

        if by_callback || model.requires_approval_when(&dirty) {
            // The hook answers with an error, which would roll back a caller's transaction and the request with it.
            let in_own_only = !options.allow_held_in_transaction;
            return match capture_save(model, &cols, &dirty, force_modification, meta, &options, in_own_only).await? {
                Some(modification) => Err(Error::Held(Box::new(modification))),
                None => Ok(()),
            };
        }
    }

    // The audit row of a direct save is written once the save went through.
    let row = saved_row(model);
    options::update(|state| {
        state.pending_audits.retain(|(saved, _)| *saved != row);
        state.pending_audits.push((row, crate::options::PendingAudit { force_modification, meta }));
    });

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
    refuse_nested: bool,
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

    require_default_connection::<M>()?;

    let changed: Vec<String> = diff.keys().filter(|key| dirty.has(key)).cloned().collect();
    let groups = resolve_groups(model, &changed)?;
    let approvals = Approvals::resolve().await?;
    let handle = approvals.handle(M::META.morph)?.clone();

    // Requests for one row wait for each other, or the same change sent twice at once would find nothing pending both
    // times and be held twice.
    let modification = db::transaction_with_attempts(ATTEMPTS, async |tx| {
        let nested = tx.level() > 1;
        if nested && refuse_nested {
            return Err(Error::HeldInTransaction(M::META.name.to_owned()).into_laravel());
        }
        handle.load(id, true).await.map_err(Error::into_laravel)?;
        hold_change::<M>(id, diff.clone(), groups.clone(), meta.clone(), options, nested)
            .await
            .map_err(Error::into_laravel)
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
    nested: bool,
) -> Result<Modification> {
    let md5 = crate::json::diff_md5(&Json::Object(diff.clone()));
    let same = || {
        Modification::query().filter(
            Modification::modifiable_type.eq(M::META.morph)
                & Modification::modifiable_id.eq(id)
                & Modification::flow.eq(Flow::Approval)
                & Modification::status.eq(Status::Pending)
                & Modification::md5.eq(md5.as_str())
                & store::live(),
        )
    };

    // The same change is already waiting for approval: do not duplicate or rewrite it. The original request wins.
    if let Some(pending) = same().first().await? {
        // Inside a caller's transaction that read may come from an older snapshot: ask for the row as it is now.
        if !nested || locked(pending.id).await?.is_some_and(|now| now.is_pending()) {
            options::set_last(&pending);
            return Ok(pending);
        }
    }

    let policy = M::policy();
    let mut new = NewModification::new(Flow::Approval, Status::Pending, diff.clone());
    (new.approvers_required, new.disapprovers_required) = policy.quorums();
    new.operation_id = options.operation_id.clone();
    new.modifiable_type = Some(M::META.morph.to_owned());
    new.modifiable_id = Some(id);
    new.meta = store::meta_of(meta);

    let modification = store::insert(new).await?;

    // A request committed after the caller's snapshot is invisible to the read above. A locking read sees it, and taking
    // it after the insert leaves no gap lock for two inserts to deadlock on.
    if nested {
        let first = same().lock_for_update().get().await?.into_iter().min_by_key(|pending| pending.id);

        if let Some(first) = first.filter(|first| first.id != modification.id) {
            Modification::query().filter(Modification::id.eq(modification.id)).delete().await?;
            options::set_last(&first);
            return Ok(first);
        }
    }

    if !groups.is_empty() {
        create_items(&modification, &groups, &diff, &policy).await?;
    }

    options::set_last(&modification);

    Ok(modification)
}

/// Splits the field groups declared by `approvable_item_groups` into the ones that actually changed in this diff.
///
/// # Errors
///
/// A group named like [`ModificationItem::KEY_UNGROUPED`], a name used twice, or a changed field in two groups: deciding
/// one group would write what the other rejects.
fn resolve_groups<M: Approvable>(model: &M, changed: &[String]) -> Result<Vec<(String, Vec<String>)>> {
    let mut resolved: Vec<(String, Vec<String>)> = model
        .approvable_item_groups(changed)
        .into_iter()
        .map(|(key, fields)| (key, fields.into_iter().filter(|field| changed.contains(field)).collect::<Vec<_>>()))
        .filter(|(_, fields)| !fields.is_empty())
        .collect();

    if resolved.is_empty() {
        return Ok(resolved);
    }

    let (mut names, mut grouped) = (HashSet::new(), HashSet::new());
    for (key, fields) in &resolved {
        let invalid =
            |why: String| Err(Error::InvalidConfiguration(format!("The item groups of [{}] {why}.", M::META.name)));
        if key == ModificationItem::KEY_UNGROUPED {
            return invalid(format!("use the reserved name [{key}]"));
        }
        if !names.insert(key) {
            return invalid(format!("use the name [{key}] twice"));
        }
        if let Some(field) = fields.iter().find(|field| !grouped.insert(field.as_str())) {
            return invalid(format!("put [{field}] in more than one group"));
        }
    }

    // A Modification with items is decided only through them, so a field outside every group needs its own item or
    // approving would mark it approved without ever writing it.
    let ungrouped: Vec<String> =
        changed.iter().filter(|field| !resolved.iter().any(|(_, fields)| fields.contains(field))).cloned().collect();

    if !ungrouped.is_empty() {
        resolved.push((ModificationItem::KEY_UNGROUPED.to_owned(), ungrouped));
    }

    Ok(resolved)
}

async fn create_items(
    modification: &Modification,
    groups: &[(String, Vec<String>)],
    diff: &Map<String, Json>,
    policy: &crate::Policy,
) -> Result<()> {
    let keys = &Config::from_app().diff_keys;
    let (approvers_required, disapprovers_required) = policy.quorums();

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
            .status(ItemStatus::Pending)
            .approvers_required(approvers_required)
            .disapprovers_required(disapprovers_required)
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
    let row = saved_row(&event.model);
    let pending = options::update(|state| {
        let index = state.pending_audits.iter().position(|(saved, _)| *saved == row)?;
        Some(state.pending_audits.swap_remove(index).1)
    })
    .flatten()
    .unwrap_or_default();

    if options.no_save_modifications {
        return Ok(());
    }

    let cols = columns(&event.model, Some(&event.changes)).await?;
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
    let mut new = NewModification::new(Flow::Direct, Status::Applied, diff);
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

    let mut new = NewModification::new(Flow::Direct, Status::Applied, diff);
    new.event_type = Some(event_type.to_owned());
    new.context = context;
    new.operation_id = operation_id.or_else(|| options::current().operation_id);
    new.occurred_at = occurred_at;
    new.modifiable_type = Some(modifiable.morph.clone());
    new.modifiable_id = Some(modifiable.id);
    new.meta = store::meta_of(options::update(|state| state.options.next_save.meta.take()).flatten());

    let modification = store::insert(new).await?;
    options::set_last(&modification);

    Ok(modification)
}

/// Create a row of a model whose creation can need approval, from its [`GatesCreation::Input`].
///
/// When [`GatesCreation::requires_approval_on_create`] says so, the creation is held according to
/// [`GatesCreation::approval_creation_mode`]: in deferred mode nothing is inserted until it is approved, in draft mode the
/// row is inserted at once with its draft column set, and hidden by [`not_draft`](crate::not_draft) until approved. In
/// either mode a second request with the same input while one is pending returns that one. When no approval is needed the
/// row is inserted.
///
/// Every insert is a model create, so the model's `creating` hook and `Created` event run: at once for a direct creation
/// and for a draft, and on approval for a deferred one.
///
/// # Errors
///
/// The database's errors, [`Error::UnknownModel`] when the model is not registered, [`Error::UnknownColumn`] when the
/// input serializes a name that is not a column, [`Error::InvalidData`] when it cannot be read back, and
/// [`Error::InvalidConfiguration`] for a model not registered with `gating_model`, or for draft mode on a model with no
/// draft column.
pub async fn create<M: GatesCreation>(input: M::Input) -> Result<Created> {
    let approvals = Approvals::resolve().await?;
    // Registered without it, a held creation could never be approved.
    if !approvals.handle(M::META.morph)?.is_gating() {
        return Err(Error::InvalidConfiguration(format!("[{}] is not registered with `gating_model`.", M::META.name)));
    }
    let config = Config::from_app();

    let (forced, meta) = options::update(|state| {
        let next = &mut state.options.next_save;
        (std::mem::take(&mut next.force_approval_update), next.meta.take())
    })
    .unwrap_or_default();

    if forced || !M::requires_approval_on_create(&input) {
        return Ok(Created::Row(insert::<M>(input, false).await?));
    }

    require_default_connection::<M>()?;

    let mode = M::approval_creation_mode();
    if mode == CreationMode::Draft && M::approval_draft_column().is_none() {
        return Err(Error::InvalidConfiguration(format!(
            "[{}] holds creations as drafts and has no draft column.",
            M::META.name
        )));
    }

    let attributes = attributes_of::<M>(&input)?;
    let diff = diff::creation(&attributes, &config);
    let md5 = crate::json::diff_md5(&Json::Object(diff.clone()));
    // Read back now: an input that cannot be would only fail once approved.
    input_from::<M>(attributes)?;

    let policy = M::policy();
    let options = options::current();
    let mut new = NewModification::new(Flow::Approval, Status::Pending, diff);
    (new.approvers_required, new.disapprovers_required) = policy.quorums();
    new.operation_id = options.operation_id;
    new.modifiable_type = Some(M::META.morph.to_owned());
    new.is_update = false;
    new.meta = store::meta_of(meta);

    let draft = (mode == CreationMode::Draft).then_some(input);
    let modification = hold_creation::<M>(new, &md5, draft).await?;

    options::set_last(&modification);

    Ok(Created::Held(modification))
}

/// A model create from `input`, with the draft column of a model that has one set to `draft`.
fn insert<M: GatesCreation>(input: M::Input, draft: bool) -> BoxFuture<'static, Result<i64>> {
    Box::pin(async move {
        let mut builder = CreateBuilder::<M>::new().fill(input);
        if let Some(column) = M::approval_draft_column() {
            builder = builder.set(column, draft);
        }

        key_to_i64::<M>(M::META.key.get(&builder.await?))
    })
}

/// The input as the request keeps it: by column, without the draft column, which this crate sets.
fn attributes_of<M: GatesCreation>(input: &M::Input) -> Result<Map<String, Json>> {
    let invalid = |why: String| Error::InvalidData(format!("The input of [{}] {why}.", M::META.name));
    let value = serde_json::to_value(input).map_err(|error| invalid(format!("cannot be serialized: {error}")))?;
    let Json::Object(mut attributes) = value else { return Err(invalid("does not serialize to an object".into())) };

    if let Some(column) = M::approval_draft_column() {
        attributes.remove(column.name());
    }

    if let Some(unknown) =
        attributes.keys().find(|name| !M::META.columns.iter().any(|column| column.name == name.as_str()))
    {
        return Err(Error::UnknownColumn { model: M::META.name.to_owned(), column: unknown.clone() });
    }

    Ok(attributes)
}

/// The request waiting with this creation, if any. `drafted` tells which mode's requests to look at.
async fn waiting_creation<M: Model>(md5: &str, drafted: bool, lock: bool) -> Result<Option<Modification>> {
    let row = if drafted { Modification::modifiable_id.is_not_null() } else { Modification::modifiable_id.is_null() };
    let query = Modification::query().filter(
        Modification::modifiable_type.eq(M::META.morph)
            & row
            & Modification::is_update.eq(false)
            & Modification::flow.eq(Flow::Approval)
            & Modification::status.eq(Status::Pending)
            & Modification::md5.eq(md5)
            & store::live(),
    );
    let query = if lock { query.lock_for_update() } else { query };
    let found = query.get().await?;

    if !drafted {
        return Ok(found.into_iter().next());
    }

    let handle = Approvals::resolve().await?.handle(M::META.morph)?.clone();
    for modification in found {
        let Some(id) = modification.modifiable_id else { continue };
        // A locking read, as an older snapshot of a caller's transaction could miss the row.
        if handle.load(id, true).await?.is_some() {
            return Ok(Some(modification));
        }
        // A draft deleted behind the package's back no longer stands for its request.
        store::release_pending_key(modification.id).await?;
    }

    Ok(None)
}

/// The pending request of a creation: the one already waiting with the same attributes, or a new one, with its row when
/// `draft` holds the input.
///
/// There is no row to lock beforehand, so identical requests are made to wait for each other by a unique column that holds
/// the model and the `md5` while a request is pending.
async fn hold_creation<M: GatesCreation>(
    new: NewModification,
    md5: &str,
    draft: Option<M::Input>,
) -> Result<Modification> {
    let key = format!("{}:{md5}", M::META.morph);
    let drafted = draft.is_some();

    if let Some(waiting) = waiting_creation::<M>(md5, drafted, false).await? {
        return Ok(waiting);
    }

    // Twice: the key may have outlived its request, and is freed before the second try.
    for _ in 0..2 {
        // Tells a clash on the key, which another request holds, from one of the model's own unique columns.
        let claimed = AtomicBool::new(false);
        let inserted = db::transaction_with_attempts(ATTEMPTS, async |_tx| {
            claimed.store(false, Ordering::Relaxed);
            let mut modification = store::insert(new.clone()).await.map_err(Error::into_laravel)?;
            store::claim_pending_key(modification.id, &key).await.map_err(Error::into_laravel)?;
            claimed.store(true, Ordering::Relaxed);

            if let Some(input) = &draft {
                let id = insert::<M>(input.clone(), true).await.map_err(Error::into_laravel)?;
                modification.update().modifiable_id(id).await?;
            }

            Ok(modification)
        })
        .await;

        match inserted {
            Ok(modification) => return Ok(modification),
            Err(error) if db::is_unique_violation(&error) && !claimed.load(Ordering::Relaxed) => {
                // A locking read sees the other request even from the older snapshot of a caller's transaction.
                if let Some(waiting) = waiting_creation::<M>(md5, drafted, true).await? {
                    return Ok(waiting);
                }
                store::release_stale_pending_key(&key).await?;
            }
            Err(error) => return Err(error.into()),
        }
    }

    Err(Error::CreationContended(M::META.name.to_owned()))
}

/// Every creation recorded for the model, decided or not.
///
/// # Errors
///
/// The database's errors.
pub async fn creations<M: Model>() -> Result<Vec<Modification>> {
    Ok(Modification::query()
        .filter(Modification::modifiable_type.eq(M::META.morph) & Modification::is_update.eq(false) & store::live())
        .get()
        .await?)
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
                & Modification::flow.eq(Flow::Approval)
                & Modification::status.eq(Status::Pending)
                & store::live(),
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
        .filter(
            Modification::modifiable_type.eq(modifiable.morph.as_str())
                & Modification::modifiable_id.eq(modifiable.id)
                & store::live(),
        )
        .get()
        .await?)
}

/// The condition that hides the rows of a model in draft mode that wait for their creation to be approved
/// (`ApprovalDraftScope`). laravel-rust has no global scopes: add it to the model's queries. A model that does not hold
/// creations as drafts has no such rows, and the condition matches every one.
///
/// ```ignore
/// Client::query().filter(approvals::not_draft::<Client>()?)
/// ```
///
/// # Errors
///
/// [`Error::NoApplication`] outside the application's context, where the creation mode cannot be known, and
/// [`Error::InvalidConfiguration`] for draft mode on a model with no draft column.
pub fn not_draft<M: GatesCreation>() -> Result<db::Condition> {
    require_application()?;

    if M::approval_creation_mode() == CreationMode::Draft {
        Ok(draft_flag::<M>()?.eq(false))
    } else {
        Ok(db::col(format!("{}.{}", M::META.table, M::META.key.name())).is_not_null())
    }
}

/// The rows of a model in draft mode that wait for their creation to be approved (`onlyApprovalDrafts`).
///
/// # Errors
///
/// Those of [`not_draft`], and [`Error::InvalidConfiguration`] for any model with no draft column.
pub fn only_drafts<M: GatesCreation>() -> Result<db::Condition> {
    require_application()?;

    Ok(draft_flag::<M>()?.eq(true))
}

/// Outside the context the settings would silently be the defaults, which can show drafts.
fn require_application() -> Result<()> {
    if laravel::context::Context::current().is_none() {
        return Err(Error::NoApplication);
    }

    Ok(())
}

fn draft_flag<M: GatesCreation>() -> Result<db::Expr> {
    let column = M::approval_draft_column()
        .ok_or_else(|| Error::InvalidConfiguration(format!("[{}] has no draft column.", M::META.name)))?;

    Ok(db::col(format!("{}.{}", M::META.table, column.name())))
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
/// change something goes through the hook, with [`NextSave::force_modification`](crate::NextSave::force_modification). Every empty diff matches, so a second
/// request while one is pending returns that one and drops its meta.
///
/// # Errors
///
/// The database's errors.
pub async fn force_modification<M: Approvable>(model: &M) -> Result<Forced> {
    let meta = options::update(|state| {
        state.options.next_save.force_modification = false;
        state.options.next_save.meta.take()
    })
    .flatten();
    let options = options::current();

    let cols = columns(model, None).await?;
    let dirty = Dirty::default();

    let gated = options.requires_approval.as_ref().is_some_and(|callback| callback(&dirty))
        || model.requires_approval_when(&dirty);

    if gated && let Some(held) = capture_save(model, &cols, &dirty, true, meta.clone(), &options, false).await? {
        return Ok(Forced::Held(held));
    }

    let mut new = NewModification::new(Flow::Direct, Status::Applied, Map::new());
    new.operation_id = options.operation_id.clone();
    new.modifiable_type = Some(M::META.morph.to_owned());
    new.modifiable_id = Some(key_to_i64::<M>(M::META.key.get(model))?);
    new.meta = store::meta_of(meta);

    let modification = store::insert(new).await?;
    options::set_last(&modification);

    Ok(Forced::Recorded(modification))
}
