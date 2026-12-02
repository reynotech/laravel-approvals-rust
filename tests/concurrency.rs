mod common;

use approvals::{Status};
use approvals::{Approver, held};
use common::{Client, Reviewer};
use laravel::model::{create, update};
use laravel::testing::prelude::*;

// Each test of this binary runs in a rolled-back transaction, so two tasks cannot hold separate connections here. The lock
// is exercised through the re-read inside the decision: a vote on a change already decided by another approver is refused.
#[laravel::test(app = common::create)]
async fn a_change_decided_meanwhile_takes_no_second_decision(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let (rita, omar) = (create!(Reviewer { name: "Rita" }).await?, create!(Reviewer { name: "Omar" }).await?);

    let stale = held(update!(client { billing_address: "1 Main St" }).await)?.unwrap();
    assert!(rita.approve(&stale, None).await?.is_accepted());

    // `stale` still says pending: the decision reads the row again under lock.
    assert_eq!(stale.status, Some(Status::Pending));
    assert!(!omar.disapprove(&stale, None).await?.is_accepted());
    assert_eq!(stale.fresh().await?.unwrap().status, Some(Status::Approved));
    assert_eq!(stale.disapprovals().await?.len(), 0);

    Ok(())
}
