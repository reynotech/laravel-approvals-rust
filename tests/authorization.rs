//! A decision is authorized on the rows the database holds, not on what the caller passes in.

mod common;

use approvals::{ItemStatus, Status};
use approvals::{Approver, Modification, ModificationItem, held};
use common::{Client, Report};
use laravel::model::{create, model, update};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

/// Authorized only on changes of `client` rows.
#[model(table = "reviewers", morph = "clients_only")]
pub struct ClientsOnly {
    pub id: i64,
    pub name: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl Approver for ClientsOnly {
    fn authorized_to_approve(&self, modification: &Modification) -> bool {
        modification.modifiable_type.as_deref() == Some("client")
    }

    fn authorized_to_disapprove(&self, modification: &Modification) -> bool {
        self.authorized_to_approve(modification)
    }
}

/// A change this approver may decide, and one on a `report`, which they may not. A report needs two approvals.
async fn changes() -> laravel::Result<(Modification, Modification, [ClientsOnly; 2])> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let allowed = held(update!(client { billing_address: "1 Main St" }).await)?.expect("held");
    let mut report = create!(Report { name: "R" }).await?;
    let forbidden = held(update!(report { rules: "forbidden" }).await)?.expect("held");
    let approvers = [create!(ClientsOnly { name: "Ana" }).await?, create!(ClientsOnly { name: "Bea" }).await?];

    Ok((allowed, forbidden, approvers))
}

async fn assert_untouched(forbidden: &Modification) -> laravel::Result<()> {
    assert_eq!(forbidden.fresh().await?.expect("kept").status, Some(Status::Pending));
    assert_eq!(forbidden.items().await?[0].status, ItemStatus::Pending);
    assert_eq!(forbidden.approvals().await?.len(), 0);
    assert_eq!(forbidden.disapprovals().await?.len(), 0);
    assert_eq!(Report::find(forbidden.modifiable_id.expect("a row")).await?.expect("kept").rules, None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_item_claiming_another_change_as_its_parent_takes_no_vote(_app: Application) -> laravel::Result<()> {
    let (allowed, forbidden, approvers) = changes().await?;
    let item = forbidden.items().await?.remove(0);
    let forged = ModificationItem { modification_id: allowed.id, ..item.clone() };

    for approver in &approvers {
        assert!(!approver.approve_item(&item, None).await?.is_accepted());
        assert!(!approver.approve_item(&forged, None).await?.is_accepted());
        assert!(!approver.disapprove_item(&forged, None).await?.is_accepted());
    }

    assert_untouched(&forbidden).await
}

#[laravel::test(app = common::create)]
async fn a_rewritten_copy_of_a_change_does_not_pass_the_rules(_app: Application) -> laravel::Result<()> {
    let (_, forbidden, approvers) = changes().await?;
    let forged = Modification { modifiable_type: Some("client".into()), ..forbidden.clone() };

    for approver in &approvers {
        assert!(!approver.approve(&forged, None).await?.is_accepted());
        assert!(!approver.disapprove(&forged, None).await?.is_accepted());
    }

    assert_untouched(&forbidden).await
}

#[laravel::test(app = common::create)]
async fn the_rules_see_the_row_whatever_the_copy_says(_app: Application) -> laravel::Result<()> {
    let (allowed, _, [ana, _]) = changes().await?;
    let stale = Modification { modifiable_type: Some("something else".into()), ..allowed.clone() };

    assert!(ana.approve(&stale, None).await?.is_accepted());
    assert_eq!(allowed.fresh().await?.expect("kept").status, Some(Status::Approved));

    Ok(())
}
