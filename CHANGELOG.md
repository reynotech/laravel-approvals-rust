# Changelog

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
