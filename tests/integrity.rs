//! Rules the stored data has to keep, and settings the application must not run with.

#![recursion_limit = "256"]

mod common;

#[path = "../database/migrations/2024_01_02_000000_add_flow_and_modification_items.rs"]
mod flow_migration;
#[path = "../database/migrations/2024_01_04_000000_add_integrity_keys.rs"]
mod keys_migration;

use approvals::{
    Approvable, Approver, Created, CreationMode, Dirty, Error, GatesCreation, Modification, Options,
    create as gated_create, held, pending_creations, scope,
};
use approvals::{Flow, ItemStatus};
use common::meta;
use common::{Client, Deferred, Report, Reviewer, input};
use laravel::db::{self, col};
use laravel::model::{Column, create, model, update};
use laravel::testing::prelude::*;
use serde_json::json;

/// Held and decided like a client, but on a connection the approval tables are not on.
#[model(table = "clients", connection = "elsewhere", morph = "elsewhere")]
pub struct Elsewhere {
    pub id: i64,
    pub name: String,
}

impl Approvable for Elsewhere {}

/// What a creation of an `elsewhere` row takes.
#[derive(Clone, serde::Serialize, serde::Deserialize, laravel::model::Fill)]
#[fills(Elsewhere)]
pub struct NewElsewhere {
    pub name: String,
}

impl GatesCreation for Elsewhere {
    type Input = NewElsewhere;

    fn requires_approval_on_create(_input: &NewElsewhere) -> bool {
        true
    }
}

/// A draft whose input names its own key, so a creation can clash with a row.
#[model(table = "clients", morph = "keyed")]
pub struct Keyed {
    pub id: i64,
    pub name: String,
    #[default]
    pub approval_pending: bool,
}

impl Approvable for Keyed {}

#[derive(Clone, serde::Serialize, serde::Deserialize, laravel::model::Fill)]
#[fills(Keyed)]
pub struct NewKeyed {
    pub id: i64,
    pub name: String,
}

impl GatesCreation for Keyed {
    type Input = NewKeyed;

    fn requires_approval_on_create(_input: &NewKeyed) -> bool {
        true
    }

    fn approval_creation_mode() -> CreationMode {
        CreationMode::Draft
    }

    fn approval_draft_column() -> Option<Column<Self, bool>> {
        Some(Keyed::approval_pending)
    }
}

/// Puts one field in two groups, so rejecting one group would not keep it from being written.
#[model(hooks, table = "reports", morph = "overlapping")]
pub struct Overlapping {
    pub id: i64,
    pub name: String,
    pub notes: Option<String>,
}

approvals::hooks!(Overlapping);

impl Approvable for Overlapping {
    fn requires_approval_when(&self, _dirty: &Dirty) -> bool {
        true
    }

    fn approvable_item_groups(&self, _dirty_keys: &[String]) -> Vec<(String, Vec<String>)> {
        vec![("first".into(), vec!["notes".into()]), ("second".into(), vec!["notes".into()])]
    }
}

fn app() -> Application {
    common::configure_with(
        |builder| builder.gating_model::<Elsewhere>().gating_model::<Keyed>().model::<Overlapping>(),
        true,
    )
    .create()
}

fn held_creation(created: Created) -> Modification {
    match created {
        Created::Held(modification) => modification,
        Created::Row(id) => panic!("row {id} was inserted"),
    }
}

async fn held_change(client: &mut Client) -> laravel::Result<Modification> {
    Ok(held(update!(client { billing_address: "1 Main St" }).await)?.expect("held"))
}

#[laravel::test(app = app)]
async fn a_model_on_another_connection_is_neither_held_nor_decided(_app: Application) -> laravel::Result<()> {
    let refused = gated_create::<Elsewhere>(NewElsewhere { name: "A".into() }).await;
    assert!(matches!(refused, Err(Error::UnsupportedConnection(_))), "{refused:?}");
    assert_eq!(pending_creations::<Elsewhere>().await?.len(), 0);

    let mut client = create!(Client { name: "Acme" }).await?;
    let rita = create!(Reviewer { name: "Rita" }).await?;
    let modification = held_change(&mut client).await?;
    db::table("modifications")
        .filter(col("id").eq(modification.id))
        .update(db::values! { modifiable_type: "elsewhere" })
        .await?;

    let decided = rita.approve(&modification, None).await;
    assert!(matches!(decided, Err(Error::UnsupportedConnection(_))), "{decided:?}");
    assert_eq!(modification.approvals().await?.len(), 0);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_field_in_two_groups_holds_nothing(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Overlapping { name: "R" }).await?;

    let error = update!(report { notes: "n" }).await.expect_err("refused");

    assert!(matches!(error.downcast_ref::<Error>(), Some(Error::InvalidConfiguration(_))), "{error}");
    assert_eq!(Modification::query().filter(Modification::modifiable_type.eq("overlapping")).count().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_soft_deleted_vote_does_not_count(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R" }).await?;
    let (rita, omar) = (create!(Reviewer { name: "Rita" }).await?, create!(Reviewer { name: "Omar" }).await?);
    let modification = held(update!(report { rules: "new" }).await)?.expect("held");
    let item = modification.items().await?.remove(0);

    assert!(rita.approve_item(&item, None).await?.is_accepted());
    db::table("approvals")
        .filter(col("modification_id").eq(modification.id))
        .update(db::values! { deleted_at: laravel::now().timestamp() })
        .await?;
    assert_eq!(modification.approvals().await?.len(), 0);

    assert!(omar.approve_item(&item, None).await?.is_accepted());
    assert_eq!(modification.items().await?.remove(0).status, ItemStatus::Pending, "one live vote of two");

    // The same approver again: their withdrawn vote gives up the key.
    assert!(rita.approve_item(&item, None).await?.is_accepted());
    assert_eq!(modification.items().await?.remove(0).status, ItemStatus::Applied);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_database_refuses_a_second_vote(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R" }).await?;
    let rita = create!(Reviewer { name: "Rita" }).await?;
    let modification = held(update!(report { rules: "new" }).await)?.expect("held");
    assert!(rita.approve(&modification, None).await?.is_accepted());

    let key =
        db::table("approvals").filter(col("modification_id").eq(modification.id)).value::<String>("vote_key").await?;
    let key = key.expect("a keyed vote");
    let repeated = db::transaction(async |_| {
        db::table("approvals")
            .insert(db::values! { modification_id: modification.id, approver_type: "reviewer", approver_id: rita.id, vote_key: key.as_str() })
            .await?;
        Ok(())
    })
    .await;

    assert!(db::is_unique_violation(&repeated.expect_err("refused")));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_decided_creation_can_be_requested_again(_app: Application) -> laravel::Result<()> {
    let rita = create!(Reviewer { name: "Rita" }).await?;
    let request = || async { gated_create::<Deferred>(input(json!({"name": "again"}))).await.map(held_creation) };

    let first = request().await?;
    assert_eq!(request().await?.id, first.id);
    assert!(rita.disapprove(&first, None).await?.is_accepted());
    let second = request().await?;
    assert_ne!(second.id, first.id);

    // Closed by a writer that knows nothing about the key, as the PHP package.
    db::table("modifications")
        .filter(col("id").eq(second.id))
        .update(db::values! { status: "rejected", active: false })
        .await?;
    assert_ne!(request().await?.id, second.id);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_diff_that_is_not_an_object_is_not_approved(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let rita = create!(Reviewer { name: "Rita" }).await?;
    let modification = held_change(&mut client).await?;
    db::table("modifications")
        .filter(col("id").eq(modification.id))
        .update(db::Values::new().set("modifications", db::Value::json(json!("broken"))))
        .await?;

    let decided = rita.approve(&modification, None).await;

    assert!(matches!(decided, Err(Error::InvalidData(_))), "{decided:?}");
    assert!(modification.fresh().await?.expect("kept").is_pending());
    assert_eq!(modification.approvals().await?.len(), 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn saves_running_together_keep_their_own_audit_options(_app: Application) -> laravel::Result<()> {
    let mut first = create!(Client { name: "First" }).await?;
    let mut second = create!(Client { name: "Second" }).await?;

    let options = Options { next_save: meta(json!({"reason": "typo"})), ..Options::default() };
    let saved = scope(options, async {
        tokio::join!(async { update!(first { name: "First!" }).await }, async {
            update!(second { name: "Second!" }).await
        })
    })
    .await
    .value;
    saved.0?;
    saved.1?;

    let rows = Modification::query().filter(Modification::flow.eq(Flow::Direct)).get().await?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().filter(|row| row.meta.is_some()).count(), 1, "the meta of one save reached its row");

    Ok(())
}

#[test]
#[should_panic(expected = "morph name [client] is registered for approvals more than once")]
fn a_model_registered_twice_does_not_boot() {
    let app = common::configure_with(|builder| builder.model::<Client>(), true).create();
    runtime().block_on(app.scope(async || {}));
}

#[test]
fn the_registry_refuses_a_second_registration() {
    let registered = approvals::Approvals::new().register::<Client>().expect("first");

    assert!(matches!(registered.register_gating::<Client>(), Err(Error::InvalidConfiguration(_))));
}

/// A second model under the morph name of another.
#[model(table = "reports", morph = "client")]
pub struct Impostor {
    pub id: i64,
    pub name: String,
}

impl Approvable for Impostor {}

#[test]
#[should_panic(expected = "morph name [client]")]
fn two_models_under_one_morph_name_do_not_boot() {
    let app = common::configure_with(|builder| builder.model::<Impostor>(), true).create();
    runtime().block_on(app.scope(async || {}));
}

#[test]
#[should_panic(expected = "Unknown approval creation mode [drfat]")]
fn an_unknown_creation_mode_does_not_boot() {
    let app = common::configure().with_env("APPROVALS_CREATION_MODE", "drfat").create();
    runtime().block_on(app.scope(async || {}));
}

#[test]
#[should_panic(expected = "three different names")]
fn repeated_diff_keys_do_not_boot() {
    let app = common::configure().with_env("APPROVALS_DIFF_KEY_MODIFIED", "ori").create();
    runtime().block_on(app.scope(async || {}));
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime")
}

fn without_media_library() -> Application {
    common::configure_with(|builder| builder, false).create()
}

#[laravel::test(app = without_media_library)]
async fn a_change_is_deleted_without_a_media_library(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let modification = held_change(&mut client).await?;

    modification.clone().delete().await?;

    assert!(modification.fresh().await?.is_none());

    Ok(())
}

// A database the PHP package migrated holds these already, with no record of the migrations having run.
#[laravel::test(app = common::create)]
async fn the_migrations_run_on_a_schema_that_already_has_their_changes(_app: Application) -> laravel::Result<()> {
    db::transaction(async |tx| {
        flow_migration::migrate(tx).await?;
        keys_migration::migrate(tx).await
    })
    .await
}

// The gate is a model hook: this is where it does not reach, as the README says.
#[laravel::test(app = common::create)]
async fn a_mass_update_does_not_pass_the_gate(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;

    Client::query()
        .filter(Client::id.eq(client.id))
        .update_values(db::Values::new().set("billing_address", "anywhere"))
        .await?;

    assert_eq!(client.fresh().await?.expect("kept").billing_address.as_deref(), Some("anywhere"));
    assert_eq!(Modification::query().count().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn creating_and_deleting_do_not_pass_the_gate(_app: Application) -> laravel::Result<()> {
    // `billing_address` is what gates an update of a client.
    let client = create!(Client { name: "Acme", billing_address: "anywhere" }).await?;
    client.clone().delete().await?;
    assert!(client.fresh().await?.is_none());

    let client = create!(Client { name: "Acme" }).await?;
    Client::query().filter(Client::id.eq(client.id)).delete().await?;
    assert!(client.fresh().await?.is_none());

    assert_eq!(Modification::query().filter(Modification::is_modification.eq(true)).count().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_query_update_does_not_pass_the_gate(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;

    Client::query().filter(Client::id.eq(client.id)).update().billing_address("anywhere").await?;

    assert_eq!(client.fresh().await?.expect("kept").billing_address.as_deref(), Some("anywhere"));
    assert_eq!(Modification::query().count().await?, 0);

    Ok(())
}

// Silencing events does not silence the hook.
#[laravel::test(app = common::create)]
async fn a_quiet_update_is_still_gated(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    let saved = update!(client { billing_address: "anywhere" }).quietly().await;

    assert!(approvals::held(saved)?.is_some());
    assert_eq!(client.fresh().await?.expect("kept").billing_address, None);

    Ok(())
}

// The package's own rows are ordinary public models: whoever can write them can say a change was approved.
#[laravel::test(app = common::create)]
async fn the_package_models_can_be_written_directly(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let mut modification = held_change(&mut client).await?;

    update!(modification { status: Some(approvals::Status::Approved), active: false }).await?;

    assert_eq!(modification.fresh().await?.expect("kept").status, Some(approvals::Status::Approved));
    assert_eq!(modification.approvals().await?.len(), 0);
    assert_eq!(client.fresh().await?.expect("kept").billing_address, None);

    Ok(())
}

// A `?` on the held error would roll the request back with the caller's transaction, and lose the change.
#[laravel::test(app = common::create)]
async fn a_save_needing_approval_is_refused_inside_a_callers_transaction(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;

    let mut inside = client.clone();
    let saved = db::transaction(async |_| {
        let saved = update!(inside { billing_address: "1 Main St" }).await;
        let error = saved.expect_err("refused");
        assert!(
            matches!(error.downcast_ref::<Error>(), Some(Error::HeldInTransaction(model)) if model == "Client"),
            "{error:?}"
        );
        assert_eq!(inside.billing_address, None, "the instance is as the row is");

        // A save the gate lets through is not concerned.
        update!(inside { name: "Acme Inc" }).await
    })
    .await;

    saved?;
    assert_eq!(client.fresh().await?.expect("kept").name, "Acme Inc");
    assert_eq!(Modification::query().filter(Modification::is_modification.eq(true)).count().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_caller_may_ask_to_hold_inside_its_transaction(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let options = Options { allow_held_in_transaction: true, ..Options::default() };

    let waiting =
        scope(options, db::transaction(async |_| held(update!(client { billing_address: "1 Main St" }).await)))
            .await
            .value?
            .expect("held");

    assert!(waiting.fresh().await?.expect("committed").is_pending());

    Ok(())
}

#[laravel::test(app = app)]
async fn a_draft_clashing_with_a_row_reports_the_database_error(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;

    let refused = gated_create::<Keyed>(NewKeyed { id: client.id, name: "Other".into() }).await;

    assert!(matches!(&refused, Err(Error::Framework(error)) if db::is_unique_violation(error)), "{refused:?}");
    assert_eq!(Modification::query().count().await?, 0);

    Ok(())
}
