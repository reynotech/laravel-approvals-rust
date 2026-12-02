mod common;

use approvals::{Approver, Attributes, Created, CreationMode, Modification, held, not_draft, only_drafts};
use common::{Client, Draft, Quorum, Reviewer};
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn attributes(value: Value) -> Attributes {
    value.as_object().cloned().expect("an object")
}

async fn reviewer(name: &str) -> laravel::Result<Reviewer> {
    create!(Reviewer { name: name }).await
}

async fn held_creation<M: approvals::GatesCreation>(attributes: Attributes) -> laravel::Result<Modification> {
    match approvals::create::<M>(attributes).await? {
        Created::Held(modification) => Ok(modification),
        Created::Row(id) => panic!("the creation was not held: row {id}"),
    }
}

#[laravel::test(app = common::create)]
async fn deferred_holds_the_creation_without_a_row(_app: Application) -> laravel::Result<()> {
    let modification = held_creation::<Quorum>(attributes(json!({"name": "Acme", "notes": null}))).await?;

    assert!(modification.is_creation() && modification.is_pending());
    assert_eq!(modification.modifiable_type.as_deref(), Some("quorum"));
    assert_eq!(modification.modifiable_id, None);
    assert_eq!(modification.modifications, json!({"name": {"ori": null, "mod": "Acme"}, "notes": {"ori": null, "mod": null, "raw": null}}));
    assert_eq!(Quorum::query().count().await?, 0);
    assert_eq!(approvals::pending_creations::<Quorum>().await?.len(), 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_inserts_the_row_once_every_approver_voted_and_links_it(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = held_creation::<Quorum>(attributes(json!({"name": "Acme", "rules": {"a": [1, 2]}, "notes": null}))).await?;

    assert!(rita.approve(&modification, None).await?);
    assert_eq!(Quorum::query().count().await?, 0);
    assert!(omar.approve(&modification, None).await?);

    let decided = modification.fresh().await?.unwrap();
    assert_eq!(decided.status.as_deref(), Some("approved"));
    let row = Quorum::find(decided.modifiable_id.expect("linked to the new row")).await?.expect("inserted");
    assert_eq!(row.name, "Acme");
    assert_eq!(row.rules, Some(json!({"a": [1, 2]})));
    assert_eq!(row.notes, None);
    // The row dates from its request.
    assert_eq!(row.created_at, decided.occurred_at);

    // Approved twice, still one row.
    assert!(!omar.approve(&decided, None).await?);
    assert_eq!(Quorum::query().count().await?, 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_rejection_leaves_nothing(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = held_creation::<Quorum>(attributes(json!({"name": "Acme"}))).await?;

    assert!(rita.disapprove(&modification, None).await?);
    assert!(omar.disapprove(&modification, None).await?);

    assert_eq!(modification.fresh().await?.unwrap().status.as_deref(), Some("rejected"));
    assert_eq!(Quorum::query().count().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_repeats_keep_the_first_request_until_it_is_decided(_app: Application) -> laravel::Result<()> {
    let rita = reviewer("Rita").await?;
    let first = held_creation::<Client>(attributes(json!({"name": "gated one", "status": "x"}))).await?;
    // The same creation is the same request, in whatever order its attributes were set.
    let second = held_creation::<Client>(attributes(json!({"status": "x", "name": "gated one"}))).await?;
    assert_eq!(first.id, second.id);

    assert!(rita.approve(&first, None).await?);
    let third = held_creation::<Client>(attributes(json!({"name": "gated one", "status": "x"}))).await?;
    assert_ne!(first.id, third.id);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_creation_the_gate_does_not_catch_is_inserted(_app: Application) -> laravel::Result<()> {
    let Created::Row(id) = approvals::create::<Client>(attributes(json!({"name": "plain"}))).await? else { panic!("inserted") };

    assert_eq!(Client::find(id).await?.unwrap().name, "plain");
    assert!(approvals::creations::<Client>().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_creation_can_be_resolved_with_no_vote(_app: Application) -> laravel::Result<()> {
    let mut modification = held_creation::<Quorum>(attributes(json!({"name": "Acme"}))).await?;

    modification.force_approval_create().await?;

    assert_eq!(modification.status.as_deref(), Some("approved"));
    assert_eq!(Quorum::find(modification.modifiable_id.unwrap()).await?.unwrap().name, "Acme");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn draft_inserts_a_hidden_row_that_approval_reveals(_app: Application) -> laravel::Result<()> {
    let rita = reviewer("Rita").await?;
    let modification = held_creation::<Draft>(attributes(json!({"name": "Acme", "approval_pending": false}))).await?;

    let id = modification.modifiable_id.expect("the hidden row");
    assert!(modification.is_creation() && modification.is_pending());
    assert_eq!(Draft::query().filter(not_draft::<Draft>()).count().await?, 0);
    assert_eq!(Draft::query().filter(only_drafts::<Draft>()).count().await?, 1);
    assert!(Draft::find(id).await?.unwrap().approval_pending);

    assert!(rita.approve(&modification, None).await?);

    assert_eq!(Draft::query().filter(not_draft::<Draft>()).count().await?, 1);
    assert!(!Draft::find(id).await?.unwrap().approval_pending);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn draft_is_deleted_by_rejection_and_repeats_make_another_request(_app: Application) -> laravel::Result<()> {
    let rita = reviewer("Rita").await?;
    let first = held_creation::<Draft>(attributes(json!({"name": "Acme"}))).await?;
    let second = held_creation::<Draft>(attributes(json!({"name": "Acme"}))).await?;
    assert_ne!(first.id, second.id);

    assert!(rita.disapprove(&first, None).await?);

    assert_eq!(Draft::find(first.modifiable_id.unwrap()).await?.map(|row| row.id), None);
    assert!(Draft::find(second.modifiable_id.unwrap()).await?.is_some());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_draft_deleted_meanwhile_cannot_be_approved_but_can_be_rejected(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = held_creation::<Draft>(attributes(json!({"name": "Acme"}))).await?;
    Draft::find(modification.modifiable_id.unwrap()).await?.unwrap().delete().await?;

    assert!(!rita.approve(&modification, None).await?);
    assert!(omar.disapprove(&modification, None).await?);
    assert_eq!(modification.fresh().await?.unwrap().status.as_deref(), Some("rejected"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn forcing_the_approval_of_a_draft_reveals_the_row(_app: Application) -> laravel::Result<()> {
    let mut modification = held_creation::<Draft>(attributes(json!({"name": "Acme"}))).await?;

    modification.force_approval_update().await?;

    assert!(!Draft::find(modification.modifiable_id.unwrap()).await?.unwrap().approval_pending);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn force_create_refuses_a_change_to_an_existing_row(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let mut modification = held(laravel::model::update!(client { billing_address: "x" }).await)?.unwrap();

    assert!(modification.force_approval_create().await.is_err());
    assert_eq!(modification.fresh().await?.unwrap().status.as_deref(), Some("pending"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_mode_comes_from_the_configuration_and_an_unknown_one_is_refused(_app: Application) -> laravel::Result<()> {
    assert_eq!(approvals::Config::default().creation.mode, CreationMode::Deferred);
    assert_eq!(CreationMode::parse("draft")?, CreationMode::Draft);
    assert!(CreationMode::parse("nonsense").is_err());

    let app = common::configure().with_env("APPROVALS_CREATION_MODE", "draft").create();
    app.scope(async || {
        laravel::db::transaction(async |_| {
            let modification = held_creation::<Client>(attributes(json!({"name": "gated draft"}))).await.map_err(laravel::Error::from)?;
            assert!(modification.modifiable_id.is_some(), "draft mode inserts the row at once");
            Ok::<_, laravel::Error>(())
        })
        .await
    })
    .await?;

    Ok(())
}
