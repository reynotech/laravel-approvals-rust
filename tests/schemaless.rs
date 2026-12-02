#![cfg(feature = "schemaless")]

mod common;

use approvals::{Approver, held};
use approvals::schemaless::Schemaless;
use common::{Profile, Reviewer};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test(app = common::create)]
async fn a_schemaless_column_holds_only_the_sub_keys_that_changed(_app: Application) -> laravel::Result<()> {
    let rita = create!(Reviewer { name: "Rita" }).await?;
    let mut profile = create!(Profile {
        name: "Ana",
        settings: Schemaless::from_value(json!({"theme": "dark", "lang": "es", "notify": {"email": true}})),
    })
    .await?;

    let mut next = profile.settings.clone();
    next.set("theme", "light").set("notify.sms", true);
    let modification = held(update!(profile { settings: next }).await)?.expect("held");

    let diff = &modification.modifications["settings"];
    assert_eq!(diff["ori"]["theme"], json!("dark"));
    assert_eq!(diff["mod"]["theme"], json!("light"));
    assert_eq!(diff["mod"]["notify"]["sms"], json!(true));
    assert!(diff["mod"].get("lang").is_none(), "an untouched sub-key is not part of the change");

    // Another save lands first on another sub-key; approving merges by path and keeps it.
    let mut concurrent = Profile::find(profile.id).await?.unwrap();
    let mut other = concurrent.settings.clone();
    other.set("lang", "en");
    // The gate holds this one too: force it through, as another request that was approved first.
    let options = approvals::Options { force_approval_update: true, ..approvals::Options::default() };
    approvals::scope(options, async { update!(concurrent { settings: other }).await }).await.value?;

    assert!(rita.approve(&modification, None).await?);

    let saved = Profile::find(profile.id).await?.unwrap();
    assert_eq!(saved.settings.get("theme"), Some(json!("light")));
    assert_eq!(saved.settings.get("notify.sms"), Some(json!(true)));
    assert_eq!(saved.settings.get("notify.email"), Some(json!(true)));
    assert_eq!(saved.settings.get("lang"), Some(json!("en")));

    Ok(())
}
