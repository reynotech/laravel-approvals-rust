mod common;

use approvals::{Approver, Modification, held};
use common::{Client, Reviewer};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test(app = common::create)]
async fn a_gated_update_is_held_and_applied_once_approved(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let reviewer = create!(Reviewer { name: "Rita" }).await?;

    let result = update!(client { billing_address: "1 Main St" }).await;
    let modification = held(result)?.expect("the change was held");

    assert_eq!(modification.status.as_deref(), Some(Modification::STATUS_PENDING));
    assert_eq!(modification.flow.as_deref(), Some(Modification::FLOW_APPROVAL));
    assert!(modification.active);
    assert_eq!(modification.modifications["billing_address"], json!({"ori": null, "mod": "1 Main St"}));

    // Nothing was written to the row.
    assert_eq!(Client::find(client.id).await?.unwrap().billing_address, None);

    assert!(reviewer.approve(&modification, Some("looks right")).await.unwrap());

    assert_eq!(Client::find(client.id).await?.unwrap().billing_address.as_deref(), Some("1 Main St"));
    let decided = modification.fresh().await?.unwrap();
    assert_eq!(decided.status.as_deref(), Some(Modification::STATUS_APPROVED));
    assert!(!decided.active);

    Ok(())
}
