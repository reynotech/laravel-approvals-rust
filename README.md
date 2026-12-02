# reynotech-laravel-approvals

A Rust port of [`reynotech/laravel-approvals`](https://github.com/reynotech/laravel-approvals) for
[Laravel for Rust](https://crates.io/crates/laravel-rust): changes to a model wait as a pending `Modification` until enough
approvers accept them, and are applied only then. It is not an official ReynoTECH or Laravel package.

```rust
let mut client = create!(Client { name: "Acme" }).await?;

// Held: nothing is written to the row.
let modification = held(update!(client { billing_address: "1 Main St" }).await)?.expect("held");

// The change is applied once enough approvals are in.
reviewer.approve(&modification, Some("looks right")).await?;
```

## Install

```toml
[dependencies]
reynotech-laravel-approvals = "0.1"
laravel = { package = "laravel-rust", version = "=0.1.0", features = ["database-mysql"] }
```

The library is imported as `approvals`. Pin `laravel-rust` to `=0.1.0`: that is the version
`spatie-laravel-package-tools` 0.1.2 requires. Features: `mysql`, `postgres`, `sqlite` choose the driver the crate is built
with (the application chooses its own), `schemaless` adds [schemaless columns](#schemaless-columns), and `media` adds [images](#images). Requires Rust 1.99.

## Set up

1. Register the package with the models that go through approvals:

```rust
use approvals::ApprovalsBuilder;

providers.add(
    ApprovalsBuilder::new()
        .model::<Report>()         // updates can need approval
        .gating_model::<Client>()  // creations can need approval too
        .provider(),
);
```

The provider loads the configuration, adds the migrations (`modifications`, `modification_items`, `approvals`,
`disapprovals`) and registers a listener that records direct saves. Only registered models can be decided: a `Modification`
stores the morph name of its model.

2. Make a model approvable. `approvals::hooks!` implements `Hooks` so every update goes through the gate:

```rust
#[model(hooks)]
pub struct Client { /* columns */ }

approvals::hooks!(Client);

impl Approvable for Client {
    fn policy() -> Policy {
        Policy { approvers_required: 2, ..Policy::default() }
    }

    fn requires_approval_when(&self, dirty: &Dirty) -> bool {
        dirty.has("billing_address")
    }
}
```

   A model has one `Hooks` impl. If yours has hooks of its own, implement `Hooks` by hand and call the gate from
   `updating`, instead of using the macro:

```rust
impl Hooks for Client {
    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        approvals::gate(self, changes).await
    }
    // creating, deleting, ...
}
```

3. Make a model an approver: `impl Approver for User {}`. Override `authorized_to_approve` and `authorized_to_disapprove`
   to add rules.

## Using it

A gated save returns `Err` carrying the held change. `held(result)` turns that into `Ok(Some(modification))`, and into
`Ok(None)` when the save went through.

```rust
let modification = held(update!(client { billing_address: "1 Main St" }).await)?;
```

`update!` compares against the instance as it stands: pass the new value in, do not mutate the instance first. A held save
inside an enclosing transaction rolls the transaction back, so read it outside, or make it the last statement.

| Call | What it does |
|---|---|
| `approver.approve(&m, reason)` / `disapprove` | Votes. Applies the change when the required approvals are in, rejects it when the required disapprovals are. Returns `Ok(false)` if the vote was not taken. |
| `approver.approve_item(&item, reason)` / `disapprove_item` | The same for one item of a change. |
| `m.force_approval_update()` | Applies a pending change with no votes. |
| `m.force_approval_create()` | The same, refusing anything but a creation. |
| `approvals::force_modification(&model)` | An empty request or audit row, for something outside the columns. |
| `approvals::record_modification(..)` | Documents an event with no diff to gate. |
| `m.approvers_remaining()` / `disapprovers_remaining()` | Votes still missing. |

A vote is one per approver and decision: switching sides removes the opposite vote, and the reason is data, not part of the
lookup. A decided change takes no more votes, and a direct audit row never takes any. Decisions run in a transaction that
locks the change and reads it again, and a vote whose effect cannot be applied is rolled back, so `approve` returns
`Ok(false)` and leaves no vote.

### The scope

`approvals::scope(options, future)` sets how the saves inside it behave and returns the result with the last modification
made:

```rust
let outcome = scope(
    Options {
        meta: Some(json!({"ticket": 42})),   // the next modification only
        operation_id: Some("op-1".into()),   // shared by every modification of the scope
        modifier: Some(Subject::of(&user)?),
        requires_approval: Some(Arc::new(|_| true)), // hold every save
        ..Options::default()
    },
    async { held(update!(client { name: "Acme Inc" }).await) },
)
.await;
```

Also `full_save`, `full_save_only_update`, `force_modification`, `no_save_modifications` and `force_approval_update`
(covers one save).

### The diff

`Modification::modifications` holds one entry per column: `{"ori": .., "mod": ..}`, plus `raw` when what a save would store
is not exactly `mod`. Approving writes `raw` if it is there. The key names come from `Config::diff_keys`. A column listed in
`Policy::mergeable` keeps only the sub-keys that changed, and an approval merges them into whatever the column holds by
then. Binary values are stored as `{"__base64": ..}`. JSON columns work as `serde_json::Value`, as `db::Json` structs and as `Json<Vec<_>>` or `Json<BTreeMap<_, _>>`; a struct only keeps the keys it has, and a `HashMap` has no stable order, so prefer `BTreeMap`.

### Partial approval

Return groups from `Approvable::approvable_item_groups` and each group with a changed column becomes a
`ModificationItem` decided on its own. Columns in no group go to an `_ungrouped` item. Item votes do not count against the
modification's quota, and voting on the modification itself decides every item still pending. The status of the
modification follows its items: `pending`, `approved`, `rejected` or `partially_resolved`.

### Creation

A model implementing `GatesCreation` holds a creation until it is approved. Creation is explicit:

```rust
match approvals::create::<Client>(attributes).await? {
    Created::Row(id) => { /* inserted, the gate did not catch it */ }
    Created::Held(modification) => { /* waiting */ }
}
```

- `deferred` (default): nothing is inserted until approved, and the row dates from the request.
- `draft`: the row is inserted at once with the draft column set (`approval_pending`), hidden from queries that add
  `not_draft::<M>()`, revealed on approval and deleted on rejection.

Choose per model with `GatesCreation::approval_creation_mode`, or for all with `APPROVALS_CREATION_MODE`.
`pending_creations::<M>()` lists the undecided ones.

### Schemaless columns

With the `schemaless` feature, a [`Schemaless`](https://crates.io/crates/laravel-schemaless-attributes) field listed in
`Policy::mergeable` is diffed by sub-key and merged by dot path:

```rust
let mut next = profile.settings.clone();
next.set("theme", "light").set("notify.sms", true);
let modification = held(update!(profile { settings: next }).await)?;
// Approving changes `theme` and `notify.sms` and keeps whatever else changed since.
```

### Images

With the `media` feature, a change can carry images, through
[spatie-laravel-medialibrary](https://crates.io/crates/spatie-laravel-medialibrary). Register its provider and the `public`
disk, then:

```rust
providers.add(approvals::medialibrary::service_provider());

let media = modification
    .add_image_bytes("front.png", bytes, &ImageMeta::new("front", "Front of the box").index(1))
    .await?;                                     // or `add_image(&upload, &meta)` for an UploadedFile

let profile = Modification::image_load(Some(&media), &["thumb", "normal", "original"]).await?;
// {"n": "front", "l": "Front of the box", "thumb": url, "normal": url, "original": url}
```

Images go to the `main` collection with a `thumb` (300x200) and a `normal` (800x600) conversion. `image_load` gives the URL of
the original for a size that has not been generated yet. Deleting a modification deletes its images, so the library must be
registered wherever a modification can be deleted. Add the feature with
`reynotech-laravel-approvals = { version = "0.1", features = ["media"] }`.

## Configuration

| Variable | Default | |
|---|---|---|
| `APPROVALS_DIFF_KEY_ORIGINAL` | `ori` | Key of the original value in a diff. |
| `APPROVALS_DIFF_KEY_MODIFIED` | `mod` | Key of the proposed value. |
| `APPROVALS_DIFF_KEY_STORED` | `raw` | Key of what an approval writes, when it is not `mod`. |
| `APPROVALS_CREATION_MODE` | `deferred` | `deferred` or `draft`. |
| `APPROVALS_CREATION_DRAFT_COLUMN` | `approval_pending` | Column that hides a draft. |

Rename the diff keys only while nothing is pending: rows already stored keep the old names.

## Not ported

Class swapping through `models.*`, casts and accessors, the global scope that hides drafts (use `not_draft`)
and the PHP release tooling. See [PORT_BACKLOG.md](PORT_BACKLOG.md) for the reasons and the
full status table.

## Tests

`tests/oracle.rs` compares the diffs and `md5` this crate stores with the ones the PHP package stores for the same changes
(the PHP output is in `tests/oracle/php.json`; `tests/oracle/OracleTest.php` regenerates it). `tests/oracle_decisions.rs` does the
same for decisions, items, creations and typed columns (`decisions.json`, `Oracle2Test.php`).

The tests run on MySQL and create their own database copies. Start the server with Quay and run:

```shell
quay start tenancy-mysql
cargo test --features "mysql schemaless media"
```

The database `approvals_rust_test` must exist on `127.0.0.1:33081`.

## License

MIT. See [LICENSE.md](LICENSE.md).
