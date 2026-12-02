mod common;

use approvals::{Approver, Created, CreationMode, Modification, Outcome, Status, held, not_draft, only_drafts};
use common::{Client, Draft, Quorum, Reviewer, input};
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn reviewer(name: &str) -> laravel::Result<Reviewer> {
    create!(Reviewer { name: name }).await
}

async fn held_creation<M: approvals::GatesCreation>(value: Value) -> laravel::Result<Modification> {
    match approvals::create::<M>(input(value)).await? {
        Created::Held(modification) => Ok(modification),
        Created::Row(id) => panic!("the creation was not held: row {id}"),
    }
}

#[laravel::test(app = common::create)]
async fn deferred_holds_the_creation_without_a_row(_app: Application) -> laravel::Result<()> {
    let modification = held_creation::<Quorum>(json!({"name": "Acme", "notes": null})).await?;

    assert!(modification.is_creation() && modification.is_pending());
    assert_eq!(modification.modifiable_type.as_deref(), Some("quorum"));
    assert_eq!(modification.modifiable_id, None);
    assert_eq!(
        modification.modifications,
        json!({"name": {"ori": null, "mod": "Acme"}, "notes": {"ori": null, "mod": null, "raw": null}})
    );
    assert_eq!(Quorum::query().count().await?, 0);
    assert_eq!(approvals::pending_creations::<Quorum>().await?.len(), 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_inserts_the_row_once_every_approver_voted_and_links_it(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = held_creation::<Quorum>(json!({"name": "Acme", "rules": {"a": [1, 2]}, "notes": null})).await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Counted);
    assert_eq!(Quorum::query().count().await?, 0);
    assert_eq!(omar.approve(&modification, None).await?, Outcome::Approved);

    let decided = modification.fresh().await?.unwrap();
    assert_eq!(decided.status, Some(Status::Approved));
    let row = Quorum::find(decided.modifiable_id.expect("linked to the new row")).await?.expect("inserted");
    assert_eq!(row.name, "Acme");
    assert_eq!(row.rules, Some(json!({"a": [1, 2]})));
    assert_eq!(row.notes, None);
    // The row dates from its request.
    assert_eq!(row.created_at, decided.occurred_at);

    // Approved twice, still one row.
    assert_eq!(omar.approve(&decided, None).await?, Outcome::NotPending);
    assert_eq!(Quorum::query().count().await?, 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_rejection_leaves_nothing(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = held_creation::<Quorum>(json!({"name": "Acme"})).await?;

    assert!(rita.disapprove(&modification, None).await?.is_accepted());
    assert!(omar.disapprove(&modification, None).await?.is_accepted());

    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Rejected));
    assert_eq!(Quorum::query().count().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_repeats_keep_the_first_request_until_it_is_decided(_app: Application) -> laravel::Result<()> {
    let rita = reviewer("Rita").await?;
    let first = held_creation::<Client>(json!({"name": "gated one", "status": "x"})).await?;
    // The same creation is the same request, in whatever order its attributes were set.
    let second = held_creation::<Client>(json!({"status": "x", "name": "gated one"})).await?;
    assert_eq!(first.id, second.id);

    assert!(rita.approve(&first, None).await?.is_accepted());
    let third = held_creation::<Client>(json!({"name": "gated one", "status": "x"})).await?;
    assert_ne!(first.id, third.id);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_creation_the_gate_does_not_catch_is_inserted(_app: Application) -> laravel::Result<()> {
    let Created::Row(id) = approvals::create::<Client>(input(json!({"name": "plain"}))).await? else {
        panic!("inserted")
    };

    assert_eq!(Client::find(id).await?.unwrap().name, "plain");
    assert!(approvals::creations::<Client>().await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_creation_can_be_resolved_with_no_vote(_app: Application) -> laravel::Result<()> {
    let mut modification = held_creation::<Quorum>(json!({"name": "Acme"})).await?;

    assert_eq!(modification.force_approval_create().await?, Outcome::Approved);

    assert_eq!(modification.status, Some(Status::Approved));
    assert_eq!(Quorum::find(modification.modifiable_id.unwrap()).await?.unwrap().name, "Acme");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn draft_inserts_a_hidden_row_that_approval_reveals(_app: Application) -> laravel::Result<()> {
    let rita = reviewer("Rita").await?;
    let modification = held_creation::<Draft>(json!({"name": "Acme"})).await?;

    let id = modification.modifiable_id.expect("the hidden row");
    assert!(modification.is_creation() && modification.is_pending());
    assert_eq!(Draft::query().filter(not_draft::<Draft>()?).count().await?, 0);
    assert_eq!(Draft::query().filter(only_drafts::<Draft>()?).count().await?, 1);
    assert!(Draft::find(id).await?.unwrap().approval_pending);

    assert!(rita.approve(&modification, None).await?.is_accepted());

    assert_eq!(Draft::query().filter(not_draft::<Draft>()?).count().await?, 1);
    assert!(!Draft::find(id).await?.unwrap().approval_pending);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn draft_repeats_keep_the_first_request_until_it_is_decided(_app: Application) -> laravel::Result<()> {
    let rita = reviewer("Rita").await?;
    let first = held_creation::<Draft>(json!({"name": "Acme"})).await?;
    let second = held_creation::<Draft>(json!({"name": "Acme"})).await?;
    assert_eq!(first.id, second.id);
    assert_eq!(Draft::query().count().await?, 1);

    assert!(rita.disapprove(&first, None).await?.is_accepted());
    assert_eq!(Draft::find(first.modifiable_id.unwrap()).await?.map(|row| row.id), None);

    let again = held_creation::<Draft>(json!({"name": "Acme"})).await?;
    assert_ne!(again.id, first.id);
    assert!(Draft::find(again.modifiable_id.unwrap()).await?.is_some());

    Ok(())
}

// A normal delete does not pass the gate: the request left behind must not answer for a new one.
#[laravel::test(app = common::create)]
async fn a_draft_deleted_behind_the_request_is_held_anew(_app: Application) -> laravel::Result<()> {
    let first = held_creation::<Draft>(json!({"name": "Acme"})).await?;
    Draft::find(first.modifiable_id.unwrap()).await?.unwrap().delete().await?;

    let second = held_creation::<Draft>(json!({"name": "Acme"})).await?;
    let third = held_creation::<Draft>(json!({"name": "Acme"})).await?;

    assert_ne!(second.id, first.id);
    assert_eq!(third.id, second.id);
    assert_eq!(Draft::query().count().await?, 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_draft_deleted_meanwhile_cannot_be_approved_but_can_be_rejected(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = held_creation::<Draft>(json!({"name": "Acme"})).await?;
    Draft::find(modification.modifiable_id.unwrap()).await?.unwrap().delete().await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::NotApplied);
    assert_eq!(omar.disapprove(&modification, None).await?, Outcome::Rejected);
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Rejected));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn forcing_the_approval_of_a_draft_reveals_the_row(_app: Application) -> laravel::Result<()> {
    let mut modification = held_creation::<Draft>(json!({"name": "Acme"})).await?;

    assert_eq!(modification.force_approval_update().await?, Outcome::Approved);

    assert!(!Draft::find(modification.modifiable_id.unwrap()).await?.unwrap().approval_pending);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn force_create_refuses_a_change_to_an_existing_row(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let mut modification = held(laravel::model::update!(client { billing_address: "x" }).await)?.unwrap();

    assert!(modification.force_approval_create().await.is_err());
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Pending));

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
            let modification = held_creation::<Client>(json!({"name": "gated draft"})).await?;
            assert!(modification.modifiable_id.is_some(), "draft mode inserts the row at once");
            Ok::<_, laravel::Error>(())
        })
        .await
    })
    .await?;

    Ok(())
}
