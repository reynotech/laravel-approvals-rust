# laravel-approvals

A Rust port of [`reynotech/laravel-approvals`](https://github.com/reynotech/laravel-approvals) for
[Laravel for Rust](https://crates.io/crates/laravel-rust): changes to a model wait as a pending `Modification` until enough
approvers accept them, and are applied only then. It is not an official ReynoTECH or Laravel package.

```rust
let mut client = create!(Client { name: "Acme" }).await?;

// Held: nothing is written to the row.
let modification = held(update!(client { billing_address: "1 Main St" }).await)?.expect("held");

// The change is applied once enough approvals are in.
let outcome = reviewer.approve(&modification, Some("looks right")).await?;
assert_eq!(outcome, Outcome::Approved);
```

## Install

```toml
[dependencies]
laravel-approvals = "0.2"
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

The application does not boot with a model registered twice, two models under one morph name, an `APPROVALS_CREATION_MODE` other than `deferred` or
`draft`, or diff keys that are empty or repeated. A model on a connection other than the default one cannot be held or
decided (`Error::UnsupportedConnection`): the approval tables and the model have to share a transaction.

When upgrading, run the migrations: holding a creation and voting need the columns the newest one adds.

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

3. Make a model an approver, and say what it may decide. **Nothing is allowed by default:**

```rust
impl Approver for User {
    fn authorized_to_approve(&self, modification: &Modification) -> bool {
        self.is_manager && modification.modifier_id != Some(self.id)
    }

    fn authorized_to_disapprove(&self, _modification: &Modification) -> bool {
        self.is_manager
    }
}
```

## Security boundaries

Read these before relying on the package to keep anything out:

- **Authorization is yours.** Both methods deny until you override them. Nothing compares the approver with the author of
  the change: do it there, as above, if authors must not approve themselves (the author is known only when the change was
  made with `Options::modifier`). `force_approval_update` asks nothing: call it only behind your own check.
- **The gate is a model hook.** `Hooks::updating` is the only thing it sees. Mass updates (`update_values`, a query's
  `update`), deletes, `create!` and raw SQL write directly. The package's own models are public and can be written too.
- **Scope options live on the task.** Inside `tokio::spawn` there is no scope: a `requires_approval` callback holds
  nothing there and there is no `modifier`. Rules that must always apply belong in `Approvable::requires_approval_when`.
  `not_draft` and `only_drafts` return `Error::NoApplication` there.
- **`create` writes what its input holds**, and the model's `creating` hook and `Created` event run. Validate the input
  as any request before passing it.
- **No tenant isolation.** The tables have no organization column: use a database per tenant, or filter by your own rules,
  including in the authorization methods and in `creations` and `pending_creations`.
- **Approvals do not run the model's update hooks or events**, and they write with `update_values`.

## Using it

A gated save returns `Err` carrying the held change. `held(result)` turns that into `Ok(Some(modification))`, and into
`Ok(None)` when the save went through.

```rust
let modification = held(update!(client { billing_address: "1 Main St" }).await)?;
```

`update!` compares against the instance as it stands: pass the new value in, do not mutate the instance first.

A save that needs approval is refused inside a transaction you opened (`Error::HeldInTransaction`, nothing written): the
request would be part of it, and a `?` on the held error would roll both back. Save outside the transaction, or ask for it
and handle the error inside:

```rust
let options = Options { allow_held_in_transaction: true, ..Options::default() };
let waiting = scope(options, db::transaction(async |_| held(update!(client { billing_address: "x" }).await))).await.value?;
```

`Error::status` is 202 for a held change, 409 for `CreationContended`, 422 for `NotACreation`, the status of a framework
error or of a file the media library refused, and 500 for the rest.

| Call | What it does |
|---|---|
| `approver.approve(&m, reason)` / `disapprove` | Votes. Applies the change when the required approvals are in, rejects it when the required disapprovals are. |
| `approver.approve_item(&item, reason)` / `disapprove_item` | The same for one item of a change. |
| `m.force_approval_update()` | Applies a pending change with no votes. |
| `m.force_approval_create()` | The same, refusing anything but a creation. |
| `approvals::force_modification(&model)` | An empty request or audit row, for something outside the columns. |
| `approvals::record_modification(..)` | Documents an event with no diff to gate. |
| `m.approvers_remaining()` / `disapprovers_remaining()` | Votes still missing. |

Votes and forced approvals return an `Outcome`. Only the first three change anything:

| `Outcome` | Meaning |
|---|---|
| `Counted` | The vote is in; more are needed. |
| `Approved` / `Rejected` | The quorum is complete and the decision was carried out. |
| `NotAuthorized` | The approver's method said no. |
| `NotPending` | Already decided, an audit row, gone, or an item of another change. |
| `Conflict` | A column changed since the request, so approving would undo that. |
| `NotApplied` | The decision could not be written, such as when the model is gone. |

A vote is one per approver and decision: switching sides removes the opposite vote, and the reason is data, not part of the
lookup. `authorized_to_approve` and `authorized_to_disapprove` see the stored change, not the copy you pass, and an item
only takes a vote as part of its own change. Decisions run in a transaction that locks the change and reads it again, and a
vote whose effect cannot be applied is rolled back with it.

`Modification::status` is a `Status` and `flow` a `Flow`; an item's status is an `ItemStatus`. The keys are
`ModificationId` and `ModificationItemId`.

### Conflicts

An approval writes a column only if it still holds what it held when the change was requested, or already holds the
requested value. Otherwise the outcome is `Conflict`, nothing is written and the change stays pending: reject it and
request it again. A `mergeable` column is compared key by key, and `updated_at` is not compared. A column changed and
changed back is not noticed. Set `Policy::overwrite_conflicts` on a model whose approvals should write regardless.

### The scope

`approvals::scope(options, future)` sets how the saves inside it behave and returns the result with the last modification
made:

```rust
let scoped = scope(
    Options {
        operation_id: Some("op-1".into()),   // shared by every modification of the scope
        modifier: Some(Subject::of(&user)?),
        requires_approval: Some(Arc::new(|_| true)), // hold every save
        next_save: NextSave { meta: Some(json!({"ticket": 42})), ..Default::default() }, // one save only
        ..Options::default()
    },
    async { held(update!(client { name: "Acme Inc" }).await) },
)
.await;
```

`Options` also has `full_save`, `full_save_only_update` and `no_save_modifications`. `NextSave` also has
`force_modification` and `force_approval_update`.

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

A model implementing `GatesCreation` holds a creation until it is approved. It declares what a creation takes:

```rust
#[derive(Clone, Serialize, Deserialize, Fill)]
#[fills(Client)]
pub struct NewClient {
    pub name: String,
    pub billing_address: Option<String>,
    #[serde(default, skip_serializing_if = "Sometimes::is_missing", serialize_with = "approvals::serialize_sometimes")]
    pub status: Sometimes<String>, // left out, the column keeps its default
}

impl GatesCreation for Client {
    type Input = NewClient;

    fn requires_approval_on_create(input: &NewClient) -> bool {
        input.billing_address.is_some()
    }
}
```

Creation is explicit:

```rust
match approvals::create::<Client>(input).await? {
    Created::Row(id) => { /* inserted, the gate did not catch it */ }
    Created::Held(modification) => { /* waiting */ }
}
```

- `deferred` (default): nothing is inserted until approved, and the row dates from the request.
- `draft`: the row is inserted at once with the draft column set, hidden from queries that add `not_draft::<M>()?`,
  revealed on approval and deleted on rejection. It needs the column:
  `fn approval_draft_column() -> Option<Column<Self, bool>> { Some(Client::approval_pending) }`.

Every insert is a model create, so `creating` hooks and `Created` events run: at once for a direct creation and for a
draft, on approval for a deferred one.

A held creation keeps the input as JSON and reads it back on approval. So the input serializes one field per column,
under the column's name, and has to survive the round trip. A held request with a value the input does not have is not
approved.

A second request with the same input returns the one already pending, in either mode: draft mode inserts no second row.

Choose per model with `GatesCreation::approval_creation_mode`, or for all with `APPROVALS_CREATION_MODE`.
`pending_creations::<M>()` lists the undecided ones.

### Schemaless columns

With the `schemaless` feature, a [`Schemaless`](https://crates.io/crates/laravel-schemaless-attributes) field listed in
`Policy::mergeable` is diffed and merged by top-level key (a key holding a dot is a name, not a path):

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

A file of any type can be attached, with the same calls: validate the upload first, since no type is filtered here (the
media library still refuses the extensions it blocks, such as `php`). Files go to the `main` collection with a `thumb` (300x200) and a `normal` (800x600) conversion. `image_load` gives the URL of
the original for a size that has not been generated yet. Deleting a modification deletes its images when the library is
registered; without it there is nothing to delete. Add the feature with
`laravel-approvals = { version = "0.2", features = ["media"] }`.

## Configuration

| Variable | Default | |
|---|---|---|
| `APPROVALS_DIFF_KEY_ORIGINAL` | `ori` | Key of the original value in a diff. |
| `APPROVALS_DIFF_KEY_MODIFIED` | `mod` | Key of the proposed value. |
| `APPROVALS_DIFF_KEY_STORED` | `raw` | Key of what an approval writes, when it is not `mod`. |
| `APPROVALS_CREATION_MODE` | `deferred` | `deferred` or `draft`. |

Rename the diff keys only while nothing is pending: rows already stored keep the old names.

## Sharing a database with the PHP package

The stored diffs match PHP's, with these limits on deciding in Rust what PHP requested:

A database the PHP package migrated is tested: its tables and migration records are taken over, and the requests it held
are approved here.

- A value PHP spells another way than the column returns it can be reported as a `Conflict`.
- A creation requested by PHP is approved only if its values deserialize into the model's `Input`.
- A `status` or `flow` outside the ones listed above makes the row fail to load.

And a `Vec<u8>` field of an `Input` is held as a list of numbers, which PHP would write as JSON text.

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

The database `approvals_rust_test` must exist on `127.0.0.1:33081`. Set `APPROVALS_TEST_URL` to use another server or
engine, with that engine's feature (`"postgres schemaless media"`, or `"sqlite schemaless media"` with
`sqlite::memory:`). `tests/independent_connections.rs` runs decisions on separate connections, so it migrates and writes
to that database itself; it does nothing on SQLite. `tests/php_database.rs` creates and drops databases of its own, so
the database user needs that right; `tests/oracle/SchemaTest.php` regenerates the PHP schema it starts from.

## Releasing

The framework does not build without a driver, so packaging needs one, and a target directory of its own keeps the
packaged sources out of later builds of the working tree:

```shell
cargo publish --features mysql --target-dir target/publish
```

## License

MIT. See [LICENSE.md](LICENSE.md).
