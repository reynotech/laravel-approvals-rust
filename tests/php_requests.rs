//! Requests the PHP package held (`tests/oracle/php.json`), decided here. A value PHP spells another way than the column
//! returns it must not pass for a change made since.

mod common;

use approvals::{Approver, Flow, Modification, Outcome, Status};
use common::{Client, Deferred, Reviewer};
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

/// The row the PHP package stored for a scenario, as a request on `modifiable`.
async fn requested_by_php(scenario: &str, morph: &str, id: Option<i64>) -> laravel::Result<Modification> {
    let all: Value = serde_json::from_str(include_str!("oracle/php.json")).expect("the oracle file is JSON");
    let entry = &all[scenario];
    let stored = entry["raw_column"].as_str().expect("the stored column");

    Modification::create()
        .is_modification(true)
        .flow(Flow::Approval)
        .status(Status::Pending)
        .modifiable_type(morph.to_owned())
        .modifiable_id(id)
        .active(true)
        .is_update(id.is_some())
        .approvers_required(1)
        .disapprovers_required(1)
        .md5(entry["md5"].as_str().expect("an md5").to_owned())
        .modifications(serde_json::from_str::<Value>(stored).expect("a diff"))
        .await
}

async fn approve(modification: &Modification) -> laravel::Result<Outcome> {
    let rita = create!(Reviewer { name: "Rita" }).await?;

    Ok(rita.approve(modification, None).await?)
}

/// A change of a JSON column, from `from` to `to`.
async fn json_change(scenario: &str, column: &str, from: Option<Value>, to: Option<Value>) -> laravel::Result<()> {
    let client = if column == "rules" {
        create!(Client { name: "c", rules: from }).await?
    } else {
        create!(Client { name: "c", extra: from }).await?
    };
    let modification = requested_by_php(scenario, "client", Some(client.id)).await?;

    assert_eq!(approve(&modification).await?, Outcome::Approved, "[{scenario}]");

    let client = Client::find(client.id).await?.expect("kept");
    let written = if column == "rules" { client.rules } else { client.extra };
    assert_eq!(written, to, "[{scenario}]");

    Ok(())
}

macro_rules! php_json_change {
    ($test:ident, $scenario:literal, $column:literal, $from:expr, $to:expr) => {
        #[laravel::test(app = common::create)]
        async fn $test(_app: Application) -> laravel::Result<()> {
            json_change($scenario, $column, $from, $to).await
        }
    };
}

php_json_change!(from_null, "array_null_to_map", "rules", None, Some(json!({"a": 1})));
php_json_change!(edit, "array_map_edit", "rules", Some(json!({"a": 1, "b": 2})), Some(json!({"a": 9, "b": 2})));
php_json_change!(remove, "array_map_remove", "rules", Some(json!({"a": 1, "b": 2})), Some(json!({"a": 1})));
php_json_change!(append, "array_list_append", "rules", Some(json!(["a", "b"])), Some(json!(["a", "b", "c"])));
php_json_change!(emptied, "array_empty_it", "rules", Some(json!(["a", "b"])), Some(json!([])));
php_json_change!(cleared, "array_clear_null", "rules", Some(json!({"a": 1})), None);
php_json_change!(accents, "array_slash_unicode", "rules", None, Some(json!({"u": "http://x/y", "n": "ñandú"})));
php_json_change!(
    dotted,
    "array_dotted_keys",
    "rules",
    Some(json!({"a.b": 1, "kept": 1})),
    Some(json!({"a.b": 2, "kept": 1}))
);
php_json_change!(merged_add, "schemaless_add_key", "extra", Some(json!({"a": 1})), Some(json!({"a": 1, "b": 2})));
php_json_change!(merged_edit, "schemaless_edit", "extra", Some(json!({"a": 1, "b": 2})), Some(json!({"a": 9, "b": 2})));
php_json_change!(merged_remove, "schemaless_remove", "extra", Some(json!({"a": 1, "b": 2})), Some(json!({"a": 1})));
php_json_change!(merged_from_null, "schemaless_null_to_map", "extra", None, Some(json!({"a": 1})));
php_json_change!(
    merged_nested,
    "schemaless_nested",
    "extra",
    Some(json!({"x": {"p": 1, "q": 2}})),
    Some(json!({"x": {"p": 1, "q": 9}}))
);

// PHP writes `1.0e+25`, which MySQL would read as another number. Compared as numbers: databases spell them their way.
#[laravel::test(app = common::create)]
async fn floats(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "c" }).await?;
    let modification = requested_by_php("array_floats", "client", Some(client.id)).await?;

    assert_eq!(approve(&modification).await?, Outcome::Approved);

    let rules = Client::find(client.id).await?.expect("kept").rules.expect("written");
    for (key, value) in [("a", 10.0), ("bb", 1.0e25), ("ccc", 1.5e-7), ("dddd", 0.1)] {
        assert_eq!(rules[key].as_f64(), Some(value), "[{key}]");
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_scalar_change(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;
    let modification = requested_by_php("scalar_update", "client", Some(client.id)).await?;

    assert_eq!(approve(&modification).await?, Outcome::Approved);
    assert_eq!(Client::find(client.id).await?.expect("kept").name, "Acme Inc");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_value_changed_since_is_still_a_conflict(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme Corp" }).await?;
    let modification = requested_by_php("scalar_update", "client", Some(client.id)).await?;

    assert_eq!(approve(&modification).await?, Outcome::Conflict);
    assert_eq!(Client::find(client.id).await?.expect("kept").name, "Acme Corp");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_creation(_app: Application) -> laravel::Result<()> {
    let modification = requested_by_php("creation_deferred", "deferred", None).await?;

    assert_eq!(approve(&modification).await?, Outcome::Approved);

    let id = modification.fresh().await?.expect("kept").modifiable_id.expect("a row");
    let row = Deferred::find(id).await?.expect("inserted");
    assert_eq!((row.name.as_str(), row.status.as_str(), row.notes), ("N", "x", None));
    assert_eq!(row.payload, Some(json!({"k": "v"})));

    Ok(())
}
