# Changelog

## 0.3.0 - 2026-12-03

### Breaking

- Requires `laravel-rust` 0.2 (it was exactly 0.1.0) and `laravel-schemaless-attributes` 0.3 for the `schemaless` feature.
- The package registers its migrations with the module-level `laravel::db::migrations!(fn ...)` of `laravel-rust` 0.2.
- Fix: `Newtype` and `Enum` are derived from `laravel::prelude`, where `laravel-rust` now exports them.
- `serde_json/float_roundtrip` is now enabled by this crate. `laravel-rust` 0.1 turned it on through a dependency; 0.2 does not, and a float in a JSON column could then be read back with a different last digit.
- The `media` feature needs a `spatie-laravel-medialibrary` that builds with `laravel-rust` 0.2. Version 0.1.4 still calls `laravel::db::migrations!` in expression position and does not compile; until it is released again, patch it in your `Cargo.toml` (`[patch.crates-io]`).

## 0.2.0

A breaking release: this is an early port that follows `laravel-rust`.

### Upgrading from 0.1

1. Run the migrations: holding a creation and voting need the columns the new one adds.
2. Implement `authorized_to_approve` and `authorized_to_disapprove` on each approver.
3. Give each `GatesCreation` model an `Input`, and `approval_draft_column` if it holds creations as drafts.
4. Handle the `Outcome` of votes and forced approvals, and the `Result` of `not_draft` and `only_drafts`.
5. Remove second registrations of a model, and write quorums as `NonZeroU32`.
6. Move gated saves out of your own transactions, or set `Options::allow_held_in_transaction` for them.

### Added

- `Outcome`, the result of a vote or a forced approval.
- `Options::allow_held_in_transaction` and `Error::HeldInTransaction`.
- `Policy::overwrite_conflicts`, for a model whose approvals write over later changes.
- `serialize_sometimes`, for a `Sometimes` field of a creation input.
- `Status`, `Flow`, `ItemStatus`, `ModificationId`, `ModificationItemId` and `NextSave`.

### Security

- Decisions are authorized on the stored `Modification`, read and locked inside the decision's transaction. In 0.1.0
  `authorized_to_approve` and `authorized_to_disapprove` judged the copy the caller passed, so a rewritten one passed the
  rules.
- `approve_item` and `disapprove_item` refuse an item that does not belong to the change it names. In 0.1.0 such an item
  was authorized against one change and decided on another.
- **Breaking:** `Approver` denies by default. Override `authorized_to_approve` and `authorized_to_disapprove`, or nothing
  can be decided.
- **Breaking:** an approval no longer writes over a column changed since the request: the outcome is `Conflict`.
  `Policy::overwrite_conflicts` restores the old behaviour. A merged column also keeps the keys set since the request when
  the approval drops one.
- **Breaking:** `not_draft` and `only_drafts` return a `Result`, an error outside the application's context, where they
  could show drafts.

### Changed (breaking)

- `create::<M>` takes the model's `GatesCreation::Input`, a `Fill` struct, instead of a map of attributes (`Attributes` is
  gone). Inserts are model creates: `creating` hooks and `Created` events run, also for drafts and approved creations.
- `GatesCreation::approval_draft_column` returns `Option<Column<Self, bool>>`, default `None`, and draft mode needs it.
  The `creation.draft_column` setting and `APPROVALS_CREATION_DRAFT_COLUMN` are gone.
- `approve`, `disapprove`, their item forms, `force_approval_update` and `force_approval_create` return an `Outcome`.
- `Modification::status` and `flow` are `Status` and `Flow`, an item's `status` is `ItemStatus`, and the `STATUS_` and
  `FLOW_` constants are gone. `recalculate_status_from_items` returns a `Status`.
- Keys are `ModificationId` and `ModificationItemId`.
- `Options` keeps what lasts the whole scope; `meta`, `force_modification` and `force_approval_update` moved to
  `Options::next_save` (`NextSave`).
- `Policy` quorums are `NonZeroU32`, and `Policy::overwrite_conflicts` is new.
- Registering a model twice, or two models under one morph name, is an error: `Approvals::register` and
  `register_gating` return a `Result`, and the application does not boot.
- `Error::Logic` is gone: `UnknownColumn`, `NotACreation`, `CreationContended` and `NoApplication` replace it, next to the
  new `InvalidData`, `InvalidConfiguration` and `UnsupportedConnection`. An `Error` of this crate that went through a
  transaction comes back as itself, not as `Error::Framework`.
- The application no longer boots with an unknown `APPROVALS_CREATION_MODE` or repeated diff keys.
- Holding fails for a field in two item groups, a group named `_ungrouped`, and a model on another connection.
- A save that needs approval is refused inside a transaction the caller opened, unless the scope allows it: the request
  was lost when the held error rolled the transaction back.
- In draft mode, an identical creation returns the pending request and inserts no second row.
- `Error::status` is 409 for `CreationContended`, 422 for `NotACreation`, and that of a framework error or a refused file,
  where it was 500. It is no longer `const`.
- A new migration: unique keys for pending creations and votes, `deleted_at` where a schema lacks it, and indexes on
  `modification_id`.

### Fixed

- Approving a change to a JSON column no longer rounds a float that PHP spells `1.0e+25` when MySQL reads it.
- Inside a caller's transaction on MySQL, a decision no longer reads from the older snapshot: a quorum could stay pending
  with every vote cast, an item rejected meanwhile could be written, and an identical request could be held twice.
- Identical deferred creations requested at once are held once.
- A draft deleted while it is being approved is no longer inserted again.
- Decisions and held changes run again when the database cancels them for a deadlock (not inside a caller's transaction).
- Approving a `mergeable` column no longer reads a key holding a dot as a path, which left the old value and added a
  nested one.
- A decimal is recorded with the scale of its column on PostgreSQL, as on MySQL. SQLite declares none. On PostgreSQL,
  saving a model with a decimal column now reads the table's columns.
- Floats are encoded for the `md5` and for JSON columns as PHP encodes them.
- Corrupt stored data is an error instead of being written as something else: a diff that is not an object, a boolean or
  integer out of range, a column that cannot be read to merge into it.
- Soft deleted votes and modifications of a legacy schema no longer count.
- Saves running together in one scope keep their own `meta` and `force_modification` on their audit rows.
- Deleting a modification no longer fails when the `media` feature is on and the media library is not registered.
- The second migration runs on a schema that already has its changes.
- The crate builds on Rust 1.99, its declared minimum.

## 0.1.0

- Port of [`reynotech/laravel-approvals`](https://github.com/reynotech/laravel-approvals) to
  [Laravel for Rust](https://crates.io/crates/laravel-rust): pending `Modification` diffs gated behind a number of
  approvers and disapprovers, applied once approved.
- `Approvable` models hold a gated update (`approvals::hooks!(Model)`, or `gate` from your own `Hooks::updating`; `held` reads the result) and audit direct saves;
  `GatesCreation` models hold a creation, deferred or as a hidden draft row.
- `Approver` models vote on a change, or on one of its items (partial approval), and decisions run in a transaction that
  locks and re-reads the change.
- `force_approval_update`, `force_approval_create`, `force_modification`, `record_modification`, `operation_id`, `meta`
  and the full-save options.
- Service provider built with `spatie-laravel-package-tools`: `APPROVALS_*` configuration, three migrations and one
  audit listener per model (`ApprovalsBuilder`).
- Feature `schemaless`: a `Schemaless` column listed in `Policy::mergeable` merges by dot path on approval.
- Feature `media`: images attached to a change (`HasModificationMedia`) through `spatie-laravel-medialibrary`:
  `Modification::add_image`, `add_image_bytes`, `images` and `image_load`, with `thumb` and `normal` conversions.
- Decisions, items, votes, creations, forced requests and typed columns match the PHP package on 45 scenarios, typed JSON columns included
  (`tests/oracle_decisions.rs`).
- Diffs match the PHP package byte for byte on the scenarios of `tests/oracle/` (stored diff and `md5`), including `raw`
  for JSON columns, `[]` for empty values and PHP's `json_encode` escaping.
- Tested on MySQL; see `PORT_BACKLOG.md` for what is not ported.
