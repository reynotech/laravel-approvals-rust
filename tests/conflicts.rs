//! Approving must not undo a change made after the request.

mod common;

use approvals::{Approvable, Approver, Dirty, ItemStatus, Modification, Outcome, Policy, Status, held};
use common::{Client, Report, Reviewer};
use laravel::db::{self, col};
use laravel::model::{create, model, update};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

/// A client whose approvals write over whatever the row holds.
#[model(hooks, table = "clients", morph = "overwriting")]
pub struct Overwriting {
    pub id: i64,
    pub name: String,
    pub billing_address: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

approvals::hooks!(Overwriting);

impl Approvable for Overwriting {
    fn policy() -> Policy {
        Policy { overwrite_conflicts: true, ..Policy::default() }
    }

    fn requires_approval_when(&self, dirty: &Dirty) -> bool {
        dirty.has("billing_address")
    }
}

fn app() -> Application {
    common::configure_with(|builder| builder.model::<Overwriting>(), true).create()
}

/// A write the gate does not see, as another process would make.
async fn write(id: i64, column: &str, value: impl Into<db::Value<'static>>) -> laravel::Result<()> {
    db::table("clients").filter(col("id").eq(id)).update(db::Values::new().set(column, value.into())).await?;

    Ok(())
}

async fn client(id: i64) -> laravel::Result<Client> {
    Ok(Client::find(id).await?.expect("the client"))
}

async fn reviewer() -> laravel::Result<Reviewer> {
    create!(Reviewer { name: "Rita" }).await
}

async fn assert_untouched(modification: &Modification) -> laravel::Result<()> {
    assert!(modification.fresh().await?.expect("kept").is_pending());
    assert_eq!(modification.approvals().await?.len(), 0, "no vote left behind");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_value_changed_since_the_request_is_not_overwritten(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let mut row = create!(Client { name: "Acme", billing_address: "old" }).await?;
    let modification = held(update!(row { billing_address: "requested" }).await)?.expect("held");
    write(row.id, "billing_address", "newer").await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Conflict);

    assert_eq!(client(row.id).await?.billing_address.as_deref(), Some("newer"));
    assert_untouched(&modification).await?;

    let mut forced = modification.clone();
    assert_eq!(forced.force_approval_update().await?, Outcome::Conflict);
    assert_eq!(client(row.id).await?.billing_address.as_deref(), Some("newer"));

    // Rejecting writes nothing, so nothing stands in its way.
    assert_eq!(rita.disapprove(&modification, None).await?, Outcome::Rejected);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_row_already_holding_the_requested_value_is_no_conflict(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let mut row = create!(Client { name: "Acme", billing_address: "old" }).await?;
    let modification = held(update!(row { billing_address: "requested" }).await)?.expect("held");
    write(row.id, "billing_address", "requested").await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Approved);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_change_to_a_column_outside_the_request_is_no_conflict(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let mut row = create!(Client { name: "Acme" }).await?;
    // `updated_at` set along with the rest is part of the diff, and every write moves it.
    let stamp = laravel::now().timestamp();
    let modification =
        held(update!(row { billing_address: "requested", updated_at: Some(stamp) }).await)?.expect("held");
    write(row.id, "name", "Acme Inc").await?;
    write(row.id, "updated_at", db::Value::Timestamp(None)).await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Approved);

    let row = client(row.id).await?;
    assert_eq!((row.name.as_str(), row.billing_address.as_deref()), ("Acme Inc", Some("requested")));

    Ok(())
}

// Each type is read back and compared: a false conflict would block every approval of such a column.
#[laravel::test(app = common::create)]
async fn untouched_values_of_every_type_are_no_conflict(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let mut row = create!(Client {
        name: "Acme",
        rules: json!({"b": 1, "a": [1.5, null, "x"]}),
        price: "10.50".parse::<laravel::numeric::Decimal>().expect("a decimal"),
        blob_value: vec![0_u8, 159, 146, 150],
        starts_at: "2026-03-04T05:06:07".parse::<laravel::time::civil::DateTime>().expect("a date and time"),
        starts_on: "2026-03-04".parse::<laravel::time::civil::Date>().expect("a date"),
    })
    .await?;
    let modification = held(
        update!(row {
            billing_address: "requested",
            rules: Some(json!({"c": true})),
            price: Some("11.00".parse::<laravel::numeric::Decimal>().expect("a decimal")),
            blob_value: Some(vec![1_u8, 255]),
            starts_at: Some("2027-01-01T00:00:00".parse::<laravel::time::civil::DateTime>().expect("a date and time")),
            starts_on: Some("2027-01-01".parse::<laravel::time::civil::Date>().expect("a date")),
        })
        .await,
    )?
    .expect("held");

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Approved);

    Ok(())
}

#[laravel::test(app = app)]
async fn a_model_may_let_approvals_overwrite(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let mut row = create!(Overwriting { name: "Acme", billing_address: "old" }).await?;
    let modification = held(update!(row { billing_address: "requested" }).await)?.expect("held");
    write(row.id, "billing_address", "newer").await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Approved);
    assert_eq!(client(row.id).await?.billing_address.as_deref(), Some("requested"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_conflicting_item_does_not_hold_back_the_others(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = (reviewer().await?, reviewer().await?);
    let mut report = create!(Report { name: "R", rules: "old rules", notes: "old notes" }).await?;
    let modification = held(update!(report { rules: "new rules", notes: "new notes" }).await)?.expect("held");
    let items = modification.items().await?;
    let (rules, notes) = (&items[0], &items[1]);
    db::table("reports").filter(col("id").eq(report.id)).update(db::values! { rules: "newer rules" }).await?;

    assert_eq!(rita.approve_item(rules, None).await?, Outcome::Counted);
    assert_eq!(omar.approve_item(rules, None).await?, Outcome::Conflict);
    // The decision as a whole is all or nothing: the notes keep no vote either.
    assert_eq!(omar.approve(&modification, None).await?, Outcome::Conflict);
    assert_eq!(modification.approvals().await?.len(), 1);

    assert_eq!(rita.approve_item(notes, None).await?, Outcome::Counted);
    assert_eq!(omar.approve_item(notes, None).await?, Outcome::Approved);

    let report = Report::find(report.id).await?.expect("kept");
    assert_eq!((report.rules.as_deref(), report.notes.as_deref()), (Some("newer rules"), Some("new notes")));
    let statuses: Vec<ItemStatus> = modification.items().await?.into_iter().map(|item| item.status).collect();
    assert_eq!(statuses, [ItemStatus::Pending, ItemStatus::Applied]);
    assert_eq!(modification.fresh().await?.expect("kept").status, Some(Status::Pending));

    Ok(())
}

async fn extra_change(before: Value, after: Value) -> laravel::Result<(i64, Modification)> {
    let mut row = create!(Client { name: "Acme", extra: before }).await?;
    // `billing_address` is what gates a client.
    let modification = held(update!(row { billing_address: "x", extra: Some(after) }).await)?.expect("held");

    Ok((row.id, modification))
}

#[laravel::test(app = common::create)]
async fn a_merged_key_changed_since_is_a_conflict(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let (id, modification) = extra_change(json!({"a": 1, "b": 1}), json!({"a": 2, "b": 1})).await?;
    write(id, "extra", db::Value::json(json!({"a": 3, "b": 1}))).await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Conflict);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn another_merged_key_changed_since_is_kept(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let (id, modification) = extra_change(json!({"a": 1, "b": 1}), json!({"a": 2, "b": 1})).await?;
    write(id, "extra", db::Value::json(json!({"a": 1, "b": 9, "c": 9}))).await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Approved);
    assert_eq!(client(id).await?.extra, Some(json!({"a": 2, "b": 9, "c": 9})));

    Ok(())
}

// Dropping a key writes the whole value, which must not take the keys set since with it.
#[laravel::test(app = common::create)]
async fn dropping_a_merged_key_keeps_the_ones_set_since(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let (id, modification) = extra_change(json!({"a": 1, "b": 1}), json!({"b": 2})).await?;
    write(id, "extra", db::Value::json(json!({"a": 1, "b": 1, "c": 9}))).await?;

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Approved);
    assert_eq!(client(id).await?.extra, Some(json!({"b": 2, "c": 9})));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn nothing_is_allowed_unless_the_approver_says_so(_app: Application) -> laravel::Result<()> {
    let mut row = create!(Client { name: "Acme" }).await?;
    let modification = held(update!(row { billing_address: "requested" }).await)?.expect("held");
    let bystander = create!(Bystander { name: "Bo" }).await?;

    assert_eq!(bystander.approve(&modification, None).await?, Outcome::NotAuthorized);
    assert_eq!(bystander.disapprove(&modification, None).await?, Outcome::NotAuthorized);
    assert_untouched(&modification).await?;
    assert_eq!(modification.disapprovals().await?.len(), 0);

    Ok(())
}

/// Implements [`Approver`] and nothing else.
#[model(table = "reviewers", morph = "bystander")]
pub struct Bystander {
    pub id: i64,
    pub name: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl Approver for Bystander {}
