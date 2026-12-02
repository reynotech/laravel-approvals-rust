# Port backlog: reynotech/laravel-approvals -> reynotech-laravel-approvals

Source: the `src/`, `config/` and `database/` trees of [reynotech/laravel-approvals](https://github.com/reynotech/laravel-approvals),
on top of [laravel-rust](https://crates.io/crates/laravel-rust) 0.1.0 (the version
[spatie-laravel-package-tools](https://crates.io/crates/spatie-laravel-package-tools) 0.1.2 requires). This file is updated
with every change to the port.

**Legend:** done and tested · partial · pending · not ported (reason given)

Tests: 48 integration tests on MySQL 8.4 (`quay start tenancy-mysql`, database `approvals_rust_test`) with the features
`schemaless` and `media`; 44 without them. They cover the workflow, votes, items, creation modes, forced requests, mergeable and schemaless
columns, and decisions on a change another approver already decided.

## Next up

- **Port the rest of the PHP suite.** The scenarios of `ApprovalWorkflowTest`, `ApprovalDecisionTest`,
  `CreationApprovalTest`, `ModificationItemWorkflowTest` and `ForcedRequestTest` are ported in the files of `tests/`.
  Still unported: morph-map variants (here every model has a morph name, so the PHP
  "class name vs morph" cases do not exist), the vetoed-save cases for deferred creations, and the two-connection lock
  test (a rolled-back test transaction holds one connection; the lock is only exercised through the re-read).
- **Run the migrations on PostgreSQL and SQLite.** They are written with the neutral schema builder and only MySQL is
  run.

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
| done | `ApprovesChanges` | `Approver` | `approve`, `disapprove`, `approve_item`, `disapprove_item`, `approvals`, `disapprovals`, `authorized_to_approve`, `authorized_to_disapprove`. |
| done | votes | `decide::record_vote` | One vote per approver per decision, switching sides deletes the opposite vote, the reason is data and not part of the lookup. |
| done | transactional decisions | `decide_modification`, `decide_item` | Locks the modification, reads it again, refuses what is no longer pending, and rolls back the vote if the effect cannot be applied (`VoteNotApplied`). |
| done | `forceApprovalUpdate`, `forceApprovalCreate` | `Modification::force_approval_update`, `force_approval_create` | The second refuses anything but a creation. |
| done | `forceModification` | `Options::force_modification`, `force_modification()` | An update that changes nothing never reaches `Hooks::updating`, so the empty request has its own function. |
| done | `recordModification`, `operation_id`, `meta` | `record_modification`, `Options::{operation_id, meta}` | `meta` covers the next save only. |
| done | `withFullSave*` | `Options::{full_save, full_save_only_update}` | |
| done | per-item (partial) approval | `Approvable::approvable_item_groups`, `ModificationItem` | `_ungrouped` item for columns in no group; statuses `applied`, `approved`, `rejected`, `partially_resolved`. |
| done | `GatesCreation`: deferred and draft | `GatesCreation`, `create::<M>`, `CreationMode`, `not_draft`, `only_drafts`, `creations`, `pending_creations` | Creation is explicit: `approvals::create::<M>(attributes)` replaces PHP's `creating` event. A deferred insert dates the row from `occurred_at`. |
| done | diff format | `diff` | `{ori, mod[, raw]}`, with the key names from `Config::diff_keys`. Mergeable object columns keep only the sub-keys that changed; `raw` appears when keys were removed, only their order changed, or the value is binary (`{"__base64": ..}`). |
| done | schemaless attributes | feature `schemaless`, `approvals::schemaless` | A `Schemaless` field listed in `Policy::mergeable` merges by dot path on approval. |
| done | `ApprovalsServiceProvider` | `ApprovalsBuilder`, `service_provider()` | Built with spatie-laravel-package-tools 0.1.2: configuration from `APPROVALS_*`, the package migrations, the `Approvals` registry singleton and one audit listener per model. |
| done | migrations | `database/migrations/*.rs` | Three, with guards (`has_table`, `has_index`), the backfill of `flow` and `status`, and the lookup indexes. |
| not ported | `models.*` (class swapping) | | Models are types, not classes resolved from configuration. Wrap or copy the types instead. |
| not ported | casts, accessors, mutators, `Expression`, encrypted attributes | | The diff is built from `Model::META` column values, which are already typed. The PHP code for settled originals and JSON equivalence exists because Eloquent hands back untyped attributes. |
| not ported | global scope hiding drafts | `not_draft::<M>()` | A condition you add to a query, as laravel-rust has no global scopes. |
| done | `HasModificationMedia` | feature `media`: `ImageMeta`, `Modification::{add_image, add_image_bytes, images, image_load}`, `HasMedia for Modification` | On top of [spatie-laravel-medialibrary](https://crates.io/crates/spatie-laravel-medialibrary) 0.1.2. `main` collection, `thumb` (300x200) and `normal` (800x600) conversions, `n`/`l`/`d`/`h` custom properties, random file name that keeps the extension. Deleting a modification deletes its images. The PHP `$meta` array aliases (`n`/`name`, `l`/`label`, ...) are plain `ImageMeta` fields. `add_image` (upload) compiles but is not tested: the tests use `add_image_bytes`, as building an `UploadedFile` needs a multipart request. |
| not ported | UUID and ULID morph keys | | Keys are `i64`. `Subject::new` takes the id as an integer. |
| not ported | `bin/bump-version.sh`, doctum docs, publish tags | | PHP release tooling. There is no config file to publish: environment variables and `with_config`. |

### Differences that follow from the framework

- An approval is written with `update_values`, which does not run the model's own hooks or dispatch `Updated`. PHP runs
  the saving listeners again on approval.
- A held save is an `Err(Held)`. Inside an enclosing transaction it rolls the transaction back, so call `held(..)` outside
  it, or keep the held save last.
- `update!` compares against the instance as it stands, so build the new value first and pass it in instead of mutating
  the instance and then saving it.

## Configuration keys

| PHP key | Rust | Status |
|---|---|---|
| `models.*` | none | **not ported**, see above |
| `diff_keys.original`, `diff_keys.modified`, `diff_keys.stored` | `diff_keys.{original, modified, stored}`; `APPROVALS_DIFF_KEY_ORIGINAL`, `_MODIFIED`, `_STORED` | done |
| `creation.mode` | `creation.mode`; `APPROVALS_CREATION_MODE` | done (`deferred` or `draft`, anything else is refused) |
| `creation.draft_column` | `creation.draft_column`; `APPROVALS_CREATION_DRAFT_COLUMN` | done |
