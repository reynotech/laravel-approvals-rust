//! The diffs and `md5` the PHP package makes, from its own code (see `tests/oracle/OracleTest.php`), against ours.
//!
//! `tests/oracle/php.json` is the output of that script on PHP 8.5 with the real package. Each test makes the same change
//! here and compares the stored diff and its `md5`.

mod common;

use approvals::{Created, Forced, Modification, force_modification, held, scope};
use common::{Client, Quorum, gate_all};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn oracle(name: &str) -> (Value, String) {
    let all: Value = serde_json::from_str(include_str!("oracle/php.json")).expect("the oracle file is JSON");
    let entry = &all[name];
    assert!(entry.is_object(), "no oracle scenario [{name}]");
    let diff: Value = serde_json::from_str(entry["modifications_json"].as_str().expect("text")).expect("a diff");

    (diff, entry["md5"].as_str().expect("an md5").to_owned())
}

fn same_as_php(name: &str, modification: &Modification) {
    let (diff, md5) = oracle(name);

    assert_eq!(modification.modifications, diff, "[{name}] the diff");
    assert_eq!(modification.md5, md5, "[{name}] the md5");
}

async fn held_update(
    client: &mut Client,
    change: impl AsyncFnOnce(&mut Client) -> laravel::Result<()>,
) -> laravel::Result<Modification> {
    let result = scope(gate_all(), async { change(client).await }).await.value;

    Ok(held(result)?.expect("held"))
}

#[laravel::test(app = common::create)]
async fn a_scalar_update(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let modification = held_update(&mut client, async |c| update!(c { name: "Acme Inc" }).await).await?;

    same_as_php("scalar_update", &modification);

    Ok(())
}

macro_rules! json_column {
    ($test:ident, $scenario:literal, $from:expr, $to:expr) => {
        #[laravel::test(app = common::create)]
        async fn $test(_app: Application) -> laravel::Result<()> {
            let from: Option<Value> = $from;
            let to: Option<Value> = $to;
            let mut client = create!(Client { name: $scenario, rules: from }).await?;
            let modification = held_update(&mut client, async |c| update!(c { rules: to }).await).await?;

            same_as_php($scenario, &modification);

            Ok(())
        }
    };
}

json_column!(a_json_column_from_null, "array_null_to_map", None, Some(json!({"a": 1})));
json_column!(a_json_column_edit, "array_map_edit", Some(json!({"a": 1, "b": 2})), Some(json!({"a": 9, "b": 2})));
json_column!(a_json_column_remove, "array_map_remove", Some(json!({"a": 1, "b": 2})), Some(json!({"a": 1})));
json_column!(a_json_list_append, "array_list_append", Some(json!(["a", "b"])), Some(json!(["a", "b", "c"])));
json_column!(a_json_list_emptied, "array_empty_it", Some(json!(["a", "b"])), Some(json!([])));
json_column!(a_json_column_cleared, "array_clear_null", Some(json!({"a": 1})), None);
json_column!(
    a_json_column_with_slashes_and_accents,
    "array_slash_unicode",
    None,
    Some(json!({"u": "http://x/y", "n": "ñandú"}))
);
json_column!(
    a_json_column_with_dotted_keys,
    "array_dotted_keys",
    Some(json!({"a.b": 1, "kept": 1})),
    Some(json!({"a.b": 2, "kept": 1}))
);

// What is written (`raw`) and the `md5` are PHP's byte for byte. In `mod`, a whole float stays `10.0` where PHP's
// `json_encode` writes `10`: the same number.
#[laravel::test(app = common::create)]
async fn a_json_column_with_floats(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "array_floats" }).await?;
    let floats = json!({"a": 10.0, "bb": 1.0e25, "ccc": 1.5e-7, "dddd": 0.1});
    let modification = held_update(&mut client, async |c| update!(c { rules: Some(floats) }).await).await?;
    let (diff, md5) = oracle("array_floats");

    assert_eq!(modification.md5, md5);
    assert_eq!(modification.modifications["rules"]["raw"], diff["rules"]["raw"]);
    for key in ["a", "bb", "ccc", "dddd"] {
        let number = |diff: &Value| diff["rules"]["mod"][key].as_f64();
        assert_eq!(number(&modification.modifications), number(&diff), "[{key}]");
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_direct_save_records_no_raw(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "D", rules: json!({"a": 1}) }).await?;
    update!(client { rules: json!({"a": 2}) }).await?;

    let audit = approvals::modifications_of(&approvals::Subject::new("client", client.id)).await?.remove(0);

    same_as_php("audit_array", &audit);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_forced_empty_request(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "F" }).await?;

    let Forced::Held(modification) = scope(gate_all(), async { force_modification(&client).await }).await.value? else {
        panic!("held");
    };

    same_as_php("forced_empty", &modification);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_deferred_creation(_app: Application) -> laravel::Result<()> {
    let input = common::input(json!({"name": "N", "status": "x", "notes": null, "payload": {"k": "v"}}));
    let Created::Held(modification) = approvals::create::<Quorum>(input).await? else { panic!("held") };

    same_as_php("creation_deferred", &modification);

    Ok(())
}

#[cfg(feature = "schemaless")]
mod schemaless {
    use approvals::schemaless::Schemaless;
    use common::Profile;

    use approvals::Options;

    use super::*;

    macro_rules! schemaless_column {
        ($test:ident, $scenario:literal, $from:expr, $to:expr) => {
            #[laravel::test(app = common::create)]
            async fn $test(_app: Application) -> laravel::Result<()> {
                let from: Option<Value> = $from;
                let to: Value = $to;
                let mut profile =
                    create!(Profile { name: "P", extra: Schemaless::from_value(from.unwrap_or_else(|| json!({}))) })
                        .await?;
                let next = Schemaless::from_value(to);
                let result = scope(
                    Options { requires_approval: Some(std::sync::Arc::new(|_| true)), ..Options::default() },
                    async { update!(profile { extra: next }).await },
                )
                .await
                .value;
                let modification = held(result)?.expect("held");

                same_as_php($scenario, &modification);

                Ok(())
            }
        };
    }

    schemaless_column!(a_schemaless_key_is_added, "schemaless_add_key", Some(json!({"a": 1})), json!({"a": 1, "b": 2}));
    schemaless_column!(
        a_schemaless_key_is_edited,
        "schemaless_edit",
        Some(json!({"a": 1, "b": 2})),
        json!({"a": 9, "b": 2})
    );
    schemaless_column!(
        a_schemaless_key_is_removed,
        "schemaless_remove",
        Some(json!({"a": 1, "b": 2})),
        json!({"a": 1})
    );
    schemaless_column!(a_schemaless_column_from_nothing, "schemaless_null_to_map", None, json!({"a": 1}));
    schemaless_column!(
        a_schemaless_nested_edit,
        "schemaless_nested",
        Some(json!({"x": {"p": 1, "q": 2}})),
        json!({"x": {"p": 1, "q": 9}})
    );
}
