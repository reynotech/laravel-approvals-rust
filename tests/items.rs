mod common;

use approvals::{Approver, Modification, ModificationItem, held};
use approvals::{ItemStatus, Status};
use common::{Report, Reviewer};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use serde_json::json;

async fn reviewer(name: &str) -> laravel::Result<Reviewer> {
    create!(Reviewer { name: name }).await
}

async fn request(report: &mut Report) -> laravel::Result<Modification> {
    Ok(held(update!(report { rules: "r2", notes: "n2" }).await)?.expect("held"))
}

async fn item(modification: &Modification, key: &str) -> laravel::Result<ModificationItem> {
    Ok(modification.items().await.unwrap().into_iter().find(|item| item.key == key).expect("the item exists"))
}

#[laravel::test(app = common::create)]
async fn a_change_with_groups_gets_one_pending_item_per_group(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let modification = request(&mut report).await?;

    let items = modification.items().await.unwrap();
    assert_eq!(items.len(), 2);
    let rules = item(&modification, "rules").await?;
    assert_eq!(rules.status, ItemStatus::Pending);
    assert_eq!(rules.original, Some(json!({"rules": "r1"})));
    assert_eq!(rules.proposed, Some(json!({"rules": "r2"})));
    assert_eq!((rules.approvers_required, rules.disapprovers_required), (2, 1));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn approving_one_item_and_rejecting_the_other_leaves_it_partially_resolved(
    _app: Application,
) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = request(&mut report).await?;

    let rules = item(&modification, "rules").await?;
    let notes = item(&modification, "notes").await?;

    // Two approvers are needed for an item.
    assert!(rita.approve_item(&rules, None).await?.is_accepted());
    assert_eq!(Report::find(report.id).await?.unwrap().rules.as_deref(), Some("r1"));
    assert!(omar.approve_item(&rules, None).await?.is_accepted());
    assert!(rita.disapprove_item(&notes, Some("wrong")).await?.is_accepted());

    let saved = Report::find(report.id).await?.unwrap();
    assert_eq!((saved.rules.as_deref(), saved.notes.as_deref()), (Some("r2"), Some("n1")));
    assert_eq!(item(&modification, "rules").await?.status, ItemStatus::Applied);
    assert_eq!(item(&modification, "notes").await?.status, ItemStatus::Rejected);
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::PartiallyResolved));

    // A decided item takes no more votes.
    assert!(!omar.approve_item(&item(&modification, "notes").await?, None).await?.is_accepted());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deciding_the_whole_change_resolves_every_pending_item(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);
    let modification = request(&mut report).await?;

    assert!(rita.approve(&modification, None).await?.is_accepted());
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Pending));
    assert!(omar.approve(&modification, None).await?.is_accepted());

    let saved = Report::find(report.id).await?.unwrap();
    assert_eq!((saved.rules.as_deref(), saved.notes.as_deref()), (Some("r2"), Some("n2")));
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Approved));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn rejecting_the_whole_change_rejects_every_pending_item(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let rita = reviewer("Rita").await?;
    let modification = request(&mut report).await?;

    assert!(rita.disapprove(&modification, None).await?.is_accepted());

    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Rejected));
    assert!(modification.items().await.unwrap().iter().all(|item| item.status == ItemStatus::Rejected));
    assert_eq!(Report::find(report.id).await?.unwrap().rules.as_deref(), Some("r1"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn item_votes_do_not_count_against_the_modification_quota(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let rita = reviewer("Rita").await?;
    let modification = request(&mut report).await?;

    assert!(rita.approve_item(&item(&modification, "rules").await?, None).await?.is_accepted());
    assert_eq!(modification.approvers_remaining().await?, 2);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn forcing_an_approval_resolves_the_items(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let mut modification = request(&mut report).await?;

    let _ = modification.force_approval_update().await?;

    assert_eq!(modification.status, Some(Status::Approved));
    let saved = Report::find(report.id).await?.unwrap();
    assert_eq!((saved.rules.as_deref(), saved.notes.as_deref()), (Some("r2"), Some("n2")));
    assert!(modification.items().await.unwrap().iter().all(|item| item.status == ItemStatus::Applied));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_group_that_did_not_change_makes_no_item(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;

    let modification = held(update!(report { rules: "r2", name: "Other" }).await)?.unwrap();

    let keys: Vec<String> = modification.items().await.unwrap().into_iter().map(|item| item.key).collect();
    // `name` is in no group: it gets the ungrouped item, and `notes` did not change, so it gets none.
    assert!(keys.contains(&"rules".to_owned()));
    assert!(keys.contains(&ModificationItem::KEY_UNGROUPED.to_owned()));
    assert!(!keys.contains(&"notes".to_owned()));

    let ungrouped = item(&modification, ModificationItem::KEY_UNGROUPED).await?;
    assert_eq!(ungrouped.proposed, Some(json!({"name": "Other"})));

    Ok(())
}
