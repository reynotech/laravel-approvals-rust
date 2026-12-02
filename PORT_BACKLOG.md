# Port backlog: reynotech/laravel-approvals -> laravel-approvals

Source: the `src/`, `config/` and `database/` trees of [reynotech/laravel-approvals](https://github.com/reynotech/laravel-approvals),
on top of [laravel-rust](https://crates.io/crates/laravel-rust) 0.1.0 (the version
[spatie-laravel-package-tools](https://crates.io/crates/spatie-laravel-package-tools) 0.1.2 requires). This file is updated
with every change to the port.

**Legend:** done and tested · partial · pending · not ported (reason given)

Tests: 181 tests on MySQL 8.4 (`quay start tenancy-mysql`, database `approvals_rust_test`) with the features
`schemaless` and `media`; 170 without them. The same suite runs on PostgreSQL 17 and SQLite. 82 of them compare with PHP (below). The PHP suite has about 350 test methods
(637 cases with data providers, 60 of them needing a real server).

## Verified against PHP

Three scripts run the real PHP package (8.5, Eloquent) and write what it stored. Rust makes the same steps and compares.

- `tests/oracle/SchemaTest.php` -> `schema_{mysql,pgsql,sqlite}.json` -> `tests/php_database.rs`: the statements PHP's
  migrations run. This crate's migrations then run on that database, with and without PHP's migration records, and the
  whole flow works on it.
- `php.json` again -> `tests/php_requests.rs`: the stored rows of PHP's requests, approved by this crate.
- `tests/oracle/OracleTest.php` -> `php.json` -> `tests/oracle.rs` (18 scenarios): the stored diff and its `md5` for a scalar
  update, JSON columns (from null, edit, remove a key, list append, emptied, cleared, slashes and accents, floats, dotted keys), a direct audit
  row, a forced empty request, a deferred creation and schemaless columns (add, edit, remove, from nothing, nested).
- `tests/oracle/Oracle2Test.php` -> `decisions.json` -> `tests/oracle_decisions.rs` (45 scenarios): for each, the rows of the
  table and the whole modification (flow, status, quorum, `md5`, diff, meta, operation id, event type, context, items,
  votes). Approve and reject a single change, a quorum of two, switching a vote, a decided change taking no votes, a rejection
  being final, `update_when_approved` off, delete on approve and on reject, a deleted model, an unauthorized approver, a direct
  audit row, partial approval by item (a vote on an item, rejecting another, a late vote, a vote on the whole change, an
  `_ungrouped` item, forcing), deferred and draft creations (approve, reject, dedupe, force), `force_approval_update`, meta
  and operation id, `force_modification` (held and direct), `record_modification` (with binary), dates, decimals, binary and
  text in a binary column, a mergeable column changed meanwhile, a full save, and several columns changed in any order.

All 61 are identical to PHP. Regenerate the files when the PHP package changes (the command is in each script).

Not compared with PHP: media, `ModelApiContractTest`, `ReviewFindingsTest`, `EloquentCastCoverageTest` and
`ServerColumnTypesTest` where they depend on Eloquent casts or soft deletes, and the cases of the PHP suite that vary the
same scenario with data providers.

## Next up

- **Port more of the PHP suite.** Morph-map variants (here every model has a morph name, so the PHP "class name vs morph"
  cases do not exist) and the vetoed-save cases for deferred creations.

## Port status

| Status | PHP | Rust | Notes |
|---|---|---|---|
| done | `Models/Modification`, `ModificationItem`, `Approval`, `Disapproval` | `Modification`, `ModificationItem`, `Approval`, `Disapproval` | `#[model]` types. Helpers: `is_pending`, `is_creation`, `modifiable`, `modifier_subject`, `items`, `approvals`, `disapprovals`, `approvers_remaining`, `disapprovers_remaining`, `active_only`, `inactive_only`, `changes`, `creations`, `modifiable_exists`, `recalculate_status_from_items`. |
| done | `Concerns/RequiresApprovalWhenChanges` (update gate) | `Approvable`, `Policy`, `gate`, `hooks!` | `approvals::hooks!(Model)` implements `Hooks` with the gate, or a model with other hooks calls `approvals::gate(self, changes)` from its own `Hooks::updating`; a held save returns `Err(Held)`. `held(result)` turns that into `Option<Modification>`. |
| done | direct audit rows | `audit_listener`, registered by `ApprovalsBuilder::model` | Listens to `Updated<M>` and records a `direct`/`applied` row. Skips `no_track_modification` columns and touches. |
| done | `requiresApprovalWhen`, callbacks | `Approvable::requires_approval_when`, `Options::requires_approval` | The callback is per scope. |
| done | `approvers_required`, `disapprovers_required` | `Policy` | Also per item. |
| done | `updateWhenApproved`, `deleteWhenApproved`, `deleteWhenDisapproved` | `Policy` | |
| done | `noTrackModification`, `mergeable` | `Policy::no_track_modification`, `Policy::mergeable` | |
| done | md5 dedupe of identical pending changes | `store::insert` | md5 of the PHP-style JSON of the diff, so a request is the same whatever order its keys were set in. |
| done | `ApprovesChanges` | `Approver` | `approve`, `disapprove`, `approve_item`, `disapprove_item` (they return an `Outcome`), `approvals`, `disapprovals`, `authorized_to_approve`, `authorized_to_disapprove` (deny by default). |
| done | votes | `decide::record_vote` | One vote per approver per decision, switching sides deletes the opposite vote, the reason is data and not part of the lookup. |
| done | transactional decisions | `decide_modification`, `decide_item` | Locks the modification, reads it again, refuses what is no longer pending, and rolls back the vote if the effect cannot be applied or would undo a later change. |
| done | `forceApprovalUpdate`, `forceApprovalCreate` | `Modification::force_approval_update`, `force_approval_create` | The second refuses anything but a creation. |
| done | `forceModification` | `NextSave::force_modification`, `force_modification()` | An update that changes nothing never reaches `Hooks::updating`, so the empty request has its own function. |
| done | `recordModification`, `operation_id`, `meta` | `record_modification`, `Options::operation_id`, `NextSave::meta` | `meta` covers the next save only. |
| done | `withFullSave*` | `Options::{full_save, full_save_only_update}` | |
| done | per-item (partial) approval | `Approvable::approvable_item_groups`, `ModificationItem` | `_ungrouped` item for columns in no group; statuses `applied`, `approved`, `rejected`, `partially_resolved`. |
| done | `GatesCreation`: deferred and draft | `GatesCreation`, `create::<M>`, `CreationMode`, `not_draft`, `only_drafts`, `creations`, `pending_creations` | Creation is explicit: `approvals::create::<M>(input)` replaces PHP's `creating` event, with a typed `Input` per model. Inserts are model creates. A deferred insert dates the row from `occurred_at`. |
| done | diff format | `diff` | `{ori, mod[, raw]}`, with the key names from `Config::diff_keys`. Mergeable object columns keep only the sub-keys that changed; `raw` appears when keys were removed, only their order changed, or the value is binary (`{"__base64": ..}`). |
| done | schemaless attributes | feature `schemaless`, `approvals::schemaless` | A `Schemaless` field listed in `Policy::mergeable` merges by top-level key on approval. |
| done | `ApprovalsServiceProvider` | `ApprovalsBuilder`, `service_provider()` | Built with spatie-laravel-package-tools 0.1.2: configuration from `APPROVALS_*`, the package migrations, the `Approvals` registry singleton and one audit listener per model. |
| done | migrations | `database/migrations/*.rs` | Four, with guards (`has_table`, `has_column`, `has_index`), the backfill of `flow` and `status`, the lookup indexes and the unique keys. |
| not ported | `models.*` (class swapping) | | Models are types, not classes resolved from configuration. Wrap or copy the types instead. |
| not ported | casts, accessors, mutators, `Expression`, encrypted attributes | | The diff is built from `Model::META` column values, which are already typed. The PHP code for settled originals and JSON equivalence exists because Eloquent hands back untyped attributes. |
| not ported | global scope hiding drafts | `not_draft::<M>()` | A condition you add to a query, as laravel-rust has no global scopes. |
| done | `HasModificationMedia` | feature `media`: `ImageMeta`, `Modification::{add_image, add_image_bytes, images, image_load}`, `HasMedia for Modification` | On top of [spatie-laravel-medialibrary](https://crates.io/crates/spatie-laravel-medialibrary) 0.1.2. `main` collection, `thumb` (300x200) and `normal` (800x600) conversions, `n`/`l`/`d`/`h` custom properties, random file name that keeps the extension. Deleting a modification deletes its images. The PHP `$meta` array aliases (`n`/`name`, `l`/`label`, ...) are plain `ImageMeta` fields. `add_image` is tested with the upload of a real multipart request. |
| not ported | UUID and ULID morph keys | | Keys are `i64`. `Subject::new` takes the id as an integer. |
| not ported | `bin/bump-version.sh`, doctum docs, publish tags | | PHP release tooling. There is no config file to publish: environment variables and `with_config`. |

### Differences by choice

- **Authorization denies by default.** PHP allows everything until the methods are overridden.
- **Approving over a newer value is a conflict**, unless `Policy::overwrite_conflicts`. PHP writes the requested value. A
  mergeable column that drops a key also keeps the keys set since the request.
- **A creation takes a typed input**, so a request PHP made is approved only if its values deserialize into it.

### Differences that follow from the framework

- **`md5` and the order of columns.** PHP builds the diff in the instance's attribute order, so the same change has a
  different `md5` on a model read from the database (column order) and on one just created (assignment order). Here the
  order is always the column order, equal to PHP's for a model read from the database, which is how the oracle compares.
  Requests dedupe against each other within each implementation; a PHP request and a Rust one for the same change can miss.
- **Typed JSON columns drop keys the type does not have.** A `db::Json` struct reads only its fields, so a key another
  writer put in the column is not in `ori`, and an approval writes the column without it. `serde_json::Value` and the
  `Schemaless` type keep every key. Not tested against PHP, as it follows from serde. Use `BTreeMap` rather than `HashMap`
  in `Json<..>`: a `HashMap` serializes in a random order, which changes `raw` and the `md5` between runs.
- **MySQL `json` columns reorder keys** (shorter first, then alphabetical), so a diff read back from the `modifications`
  column has its keys in that order. The stored text of `mod`/`raw` and the `md5` come from before the write. Same values,
  PHP on a `json` column does the same.

- **No `auth()->user()`.** PHP records the authenticated user as the modifier. laravel-rust has no ambient user, so the
  modifier is `Options::modifier` (`Subject::of(&user)`); without it the modifier is empty.
- **No soft deletes.** laravel-rust 0.1.0 has none, so the PHP paths that restore a soft-deleted row on approval and look
  past `SoftDeletingScope` do not exist. Rows of the approval tables a legacy schema soft deleted are skipped.
- **A listener cannot veto an approval.** PHP saves the model on approval, so a `saving` listener that returns false keeps
  the change pending and undoes the vote. Here the write skips the model's hooks and events (below), so there is nothing
  to veto; the PHP tests about vetoed approvals have no equivalent.
- **The model is the row again once its change is held** (`gate` reloads it), as PHP resets it to its original attributes.
  This costs one `SELECT` per held update.

- An approval is written with `update_values`, which does not run the model's own hooks or dispatch `Updated`. PHP runs
  the saving listeners again on approval.
- Pending deferred creations and votes are also unique in the database (`pending_key`, `vote_key`), columns a PHP writer
  leaves empty.
- Authorization and item ownership are checked on the locked rows. PHP asks about the instance the caller holds.
- A merge takes each key of the diff by name. PHP's `set` reads a key holding a dot as a path.
- Inside a caller's transaction, the reads of a decision lock, as MySQL would otherwise answer from an older snapshot.
- A held save is an `Err(Held)`. Inside a transaction the caller opened it is refused unless
  `Options::allow_held_in_transaction` is set, as the error would roll the request back.
- An identical creation in draft mode returns the pending request. PHP inserts another row.
- `update!` compares against the instance as it stands, so build the new value first and pass it in instead of mutating
  the instance and then saving it.

## Configuration keys

| PHP key | Rust | Status |
|---|---|---|
| `models.*` | none | **not ported**, see above |
| `diff_keys.original`, `diff_keys.modified`, `diff_keys.stored` | `diff_keys.{original, modified, stored}`; `APPROVALS_DIFF_KEY_ORIGINAL`, `_MODIFIED`, `_STORED` | done |
| `creation.mode` | `creation.mode`; `APPROVALS_CREATION_MODE` | done (`deferred` or `draft`, anything else is refused) |
| `creation.draft_column` | `GatesCreation::approval_draft_column`, a typed column of each model | **not ported** as a setting |
