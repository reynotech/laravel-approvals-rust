//! What the PHP package stores when changes are decided, split in items, created, forced and typed, against ours.
//!
//! `tests/oracle/decisions.json` is the output of `tests/oracle/Oracle2Test.php` on PHP 8.5 with the real package. Each
//! scenario here does the same steps and builds the same observation: the rows of the table, the modification (flow, status,
//! quorum, `md5`, diff, meta, ...), its items and its votes.

mod common;

use approvals::NextSave;
use approvals::{
    Approver, Created, Forced, Modification, Options, RecordedItem, Subject, force_modification, held, scope,
};
use base64::Engine as _;
use common::meta;
use common::{
    Client, Deferred, DeleteOnApprove, DeleteOnReject, Draft, Guest, NoWrite, Quorum, Report, Reviewer, gate_all,
};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use serde_json::{Map, Value, json};

type Out = laravel::Result<Value>;

fn php(name: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("oracle/decisions.json")).expect("the oracle file is JSON");
    all.get(name).unwrap_or_else(|| panic!("no oracle scenario [{name}]")).clone()
}

/// What PHP's `json_decode(.., true)` leaves of a value: an empty object is an empty list.
fn plain(value: Value) -> Value {
    match value {
        Value::Object(map) if map.is_empty() => json!([]),
        Value::Object(map) => Value::Object(map.into_iter().map(|(key, value)| (key, plain(value))).collect()),
        Value::Array(list) => Value::Array(list.into_iter().map(plain).collect()),
        other => other,
    }
}

fn client_row(row: &Client) -> Value {
    let stored = |value: &Option<Value>| value.clone().map_or(Value::Null, plain);

    json!({
        "name": row.name,
        "status": row.status,
        "billing_address": row.billing_address,
        "rules": stored(&row.rules),
        "extra": stored(&row.extra),
        "payload": stored(&row.payload),
        "notes": row.notes,
        "price": row.price.as_ref().map(|price| format!("{price:.2}")),
        "blob_value": row.blob_value.as_ref().map(|bytes| json!({"__base64": base64::engine::general_purpose::STANDARD.encode(bytes)})),
        "approval_pending": row.approval_pending,
        "starts_at": row.starts_at.map(|at| at.strftime("%Y-%m-%d %H:%M:%S").to_string()),
        "starts_on": row.starts_on.map(|on| on.to_string()),
    })
}

enum Table {
    Clients,
    Reports,
    Documents,
}

async fn rows(table: &Table) -> laravel::Result<Value> {
    Ok(match table {
        Table::Clients => Value::Array(Client::query().order_by(Client::id).get().await?.iter().map(client_row).collect()),
        Table::Documents => Value::Array(
            common::Document::query()
                .order_by(common::Document::id)
                .get()
                .await?
                .iter()
                .map(|row| {
                    json!({
                        "name": row.name,
                        "settings": row.settings.as_ref().map(|settings| plain(serde_json::to_value(settings).unwrap())),
                        "tags": row.tags.as_ref().map(|tags| plain(serde_json::to_value(&tags.0).unwrap())),
                        "scores": row.scores.as_ref().map(|scores| plain(serde_json::to_value(&scores.0).unwrap())),
                    })
                })
                .collect(),
        ),
        Table::Reports => Value::Array(
            Report::query()
                .order_by(Report::id)
                .get()
                .await?
                .iter()
                .map(|row| json!({"name": row.name, "rules": row.rules, "notes": row.notes}))
                .collect(),
        ),
    })
}

fn vote_rows(votes: impl IntoIterator<Item = (Option<String>, Option<i64>)>) -> Value {
    let mut votes: Vec<_> = votes.into_iter().collect();
    votes.sort_by(|a, b| a.0.cmp(&b.0));

    Value::Array(votes.into_iter().map(|(reason, item)| json!({"reason": reason, "item": item.is_some()})).collect())
}

/// The same observation `Oracle2Test::observe` makes.
async fn observe(modification: Option<&Modification>, table: Table) -> Out {
    let mut out = Map::new();
    out.insert("rows".into(), rows(&table).await?);

    let Some(modification) = modification else {
        out.insert("modification".into(), Value::Null);
        return Ok(Value::Object(out));
    };

    // A model that deletes its decided changes leaves nothing to look at.
    let Some(fresh) = modification.fresh().await? else {
        out.insert("modification".into(), Value::Null);
        return Ok(Value::Object(out));
    };
    out.insert(
        "modification".into(),
        json!({
            "flow": fresh.flow, "status": fresh.status, "is_update": fresh.is_update, "active": fresh.active,
            "is_modification": fresh.is_modification, "approvers_required": fresh.approvers_required,
            "disapprovers_required": fresh.disapprovers_required, "md5": fresh.md5,
            "modifications": plain(fresh.modifications.clone()), "meta": fresh.meta.clone().map(plain),
            "operation_id": fresh.operation_id, "event_type": fresh.event_type, "context": fresh.context.clone().map(plain),
            "modifiable_type": fresh.modifiable_type, "linked": fresh.modifiable_id.is_some(),
            "has_occurred_at": fresh.occurred_at.is_some(),
        }),
    );
    out.insert(
        "items".into(),
        Value::Array(
            fresh
                .items()
                .await?
                .into_iter()
                .map(|item| {
                    json!({
                        "key": item.key, "original": item.original.map(plain), "proposed": item.proposed.map(plain),
                        "status": item.status, "approvers_required": item.approvers_required,
                        "disapprovers_required": item.disapprovers_required,
                    })
                })
                .collect(),
        ),
    );
    out.insert(
        "approvals".into(),
        vote_rows(
            fresh.approvals().await?.into_iter().map(|vote| (vote.reason, vote.modification_item_id.map(|id| id.0))),
        ),
    );
    out.insert(
        "disapprovals".into(),
        vote_rows(
            fresh.disapprovals().await?.into_iter().map(|vote| (vote.reason, vote.modification_item_id.map(|id| id.0))),
        ),
    );

    Ok(Value::Object(out))
}

async fn same(name: &str, ours: Value) {
    pretty_assertions_eq(name, php(name), ours);
}

/// The first path where the two differ, with what each has there.
fn difference(php: &Value, ours: &Value, path: &str) -> Option<String> {
    match (php, ours) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().chain(b.keys().filter(|key| !a.contains_key(*key))) {
                let (left, right) = (a.get(key).unwrap_or(&Value::Null), b.get(key).unwrap_or(&Value::Null));
                if a.contains_key(key) != b.contains_key(key) {
                    return Some(format!(
                        "{path}.{key}: PHP {} / ours {}",
                        a.get(key).map_or("absent".into(), Value::to_string),
                        b.get(key).map_or("absent".into(), Value::to_string)
                    ));
                }
                if let Some(found) = difference(left, right, &format!("{path}.{key}")) {
                    return Some(found);
                }
            }
            None
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(index, (left, right))| difference(left, right, &format!("{path}[{index}]"))),
        _ => (php != ours).then(|| format!("{path}: PHP {php} / ours {ours}")),
    }
}

fn pretty_assertions_eq(name: &str, php: Value, ours: Value) {
    if let Some(found) = difference(&php, &ours, "") {
        eprintln!(
            "PHP  {}\nours {}",
            php.pointer("/held/modification/modifications").unwrap_or(&Value::Null),
            ours.pointer("/held/modification/modifications").unwrap_or(&Value::Null)
        );
        panic!("[{name}] differs from PHP at {found}");
    }
}

async fn reviewers() -> laravel::Result<(Reviewer, Reviewer)> {
    Ok((create!(Reviewer { name: "Rita" }).await?, create!(Reviewer { name: "Omar" }).await?))
}

/// A save that is held whatever the model asks for, as the PHP fixtures do with `gateChanges`.
macro_rules! hold {
    ($model:ident { $($change:tt)* }) => {{
        let result = scope(gate_all(), async { update!($model { $($change)* }).await }).await.value;

        held(result)?.expect("held")
    }};
}

fn bytes64(bytes: &[u8]) -> Value {
    json!({"__base64": base64::engine::general_purpose::STANDARD.encode(bytes)})
}

// ---- decisions on a single change

#[laravel::test(app = common::create)]
async fn approve_single(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let m = hold!(client { billing_address: "1 Main St" });
    let held = observe(Some(&m), Table::Clients).await?;
    let result = rita.approve(&m, Some("looks right")).await?.is_accepted();

    same(
        "approve_single",
        json!({"held": held, "result": result, "approved": observe(Some(&m), Table::Clients).await?}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn disapprove_single(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let m = hold!(client { billing_address: "x" });
    let result = rita.disapprove(&m, Some("no")).await?.is_accepted();

    same("disapprove_single", json!({"result": result, "rejected": observe(Some(&m), Table::Clients).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn quorum_two_approvers(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = reviewers().await?;
    let created = create!(Quorum { name: "q" }).await?;
    let mut quorum = Quorum::find(created.id).await?.expect("the row");
    let m = hold!(quorum { notes: "x", status: "live" });
    let first = rita.approve(&m, Some("first")).await?.is_accepted();
    let again = rita.approve(&m, Some("another reason")).await?.is_accepted();
    let mid = observe(Some(&m), Table::Clients).await?;
    let second = omar.approve(&m, None).await?.is_accepted();

    same(
        "quorum_two_approvers",
        json!({"first": first, "again": again, "mid": mid, "second": second, "done": observe(Some(&m), Table::Clients).await?}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn switch_vote(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let created = create!(Quorum { name: "q" }).await?;
    let mut quorum = Quorum::find(created.id).await?.expect("the row");
    let m = hold!(quorum { status: "live" });
    let _ = rita.disapprove(&m, Some("no")).await?;
    let one = observe(Some(&m), Table::Clients).await?;
    let _ = rita.approve(&m, Some("yes")).await?;

    same("switch_vote", json!({"disapproved": one, "switched": observe(Some(&m), Table::Clients).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn decided_takes_no_votes(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = reviewers().await?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let m = hold!(client { billing_address: "x" });
    let _ = rita.approve(&m, None).await?;
    let (approve, disapprove) =
        (omar.approve(&m, None).await?.is_accepted(), omar.disapprove(&m, None).await?.is_accepted());

    same(
        "decided_takes_no_votes",
        json!({"approve": approve, "disapprove": disapprove, "obs": observe(Some(&m), Table::Clients).await?}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn rejection_is_final(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = reviewers().await?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let m = hold!(client { billing_address: "x" });
    let _ = rita.disapprove(&m, None).await?;
    let approve = omar.approve(&m, None).await?.is_accepted();

    same("rejection_is_final", json!({"approve": approve, "obs": observe(Some(&m), Table::Clients).await?})).await;

    Ok(())
}

macro_rules! on_decision {
    ($test:ident, $scenario:literal, $model:ident, $vote:ident) => {
        #[laravel::test(app = common::create)]
        async fn $test(_app: Application) -> laravel::Result<()> {
            let (rita, _) = reviewers().await?;
            let mut model = create!($model { name: "n" }).await?;
            let m = hold!(model { billing_address: "x" });
            let _ = rita.$vote(&m, None).await?;

            same($scenario, observe(Some(&m), Table::Clients).await?).await;

            Ok(())
        }
    };
}

on_decision!(update_when_approved_false, "update_when_approved_false", NoWrite, approve);
on_decision!(delete_when_approved, "delete_when_approved", DeleteOnApprove, approve);
on_decision!(delete_when_disapproved, "delete_when_disapproved", DeleteOnReject, disapprove);

#[laravel::test(app = common::create)]
async fn modifiable_deleted(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = reviewers().await?;
    let mut client = create!(Client { name: "n" }).await?;
    let m = hold!(client { billing_address: "x" });
    client.delete().await?;
    let approve = rita.approve(&m, None).await?.is_accepted();
    let mid = observe(Some(&m), Table::Clients).await?;
    let reject = omar.disapprove(&m, None).await?.is_accepted();

    same(
        "modifiable_deleted",
        json!({"approve": approve, "mid": mid, "reject": reject, "end": observe(Some(&m), Table::Clients).await?}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn unauthorized(_app: Application) -> laravel::Result<()> {
    let guest = create!(Guest { name: "g" }).await?;
    let mut client = create!(Client { name: "n" }).await?;
    let m = hold!(client { billing_address: "x" });
    let (approve, disapprove) =
        (guest.approve(&m, None).await?.is_accepted(), guest.disapprove(&m, None).await?.is_accepted());

    same(
        "unauthorized",
        json!({"approve": approve, "disapprove": disapprove, "obs": observe(Some(&m), Table::Clients).await?}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn direct_save_audit(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    update!(client { name: "Acme Inc" }).await?;
    let audit = approvals::modifications_of(&Subject::new("client", client.id)).await?.remove(0);

    same("direct_save_audit", observe(Some(&audit), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn multi_column(_app: Application) -> laravel::Result<()> {
    let created = create!(Client { name: "Acme" }).await?;
    let mut client = Client::find(created.id).await?.expect("the row");
    let m =
        hold!(client { status: "live", notes: "n", name: "Z", billing_address: "x", rules: json!({"b": 1, "a": 2}) });

    same("multi_column", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

// ---- items

#[laravel::test(app = common::create)]
async fn items_partial(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = reviewers().await?;
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let m = hold!(report { rules: "r2", notes: "n2" });
    let held = observe(Some(&m), Table::Reports).await?;
    let item = async |key: &str| {
        m.items().await.map(|items| items.into_iter().find(|item| item.key == key).expect("the item"))
    };

    let _ = rita.approve_item(&item("rules").await?, None).await?;
    let one = observe(Some(&m), Table::Reports).await?;
    let _ = omar.approve_item(&item("rules").await?, None).await?;
    let _ = rita.disapprove_item(&item("notes").await?, Some("wrong")).await?;
    let late = omar.approve_item(&item("notes").await?, None).await?.is_accepted();

    same(
        "items_partial",
        json!({"held": held, "one_vote": one, "late": late, "end": observe(Some(&m), Table::Reports).await?}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn items_global_approve(_app: Application) -> laravel::Result<()> {
    let (rita, omar) = reviewers().await?;
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let m = hold!(report { rules: "r2", notes: "n2" });
    let _ = rita.approve(&m, None).await?;
    let mid = observe(Some(&m), Table::Reports).await?;
    let _ = omar.approve(&m, None).await?;

    same("items_global_approve", json!({"mid": mid, "end": observe(Some(&m), Table::Reports).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn items_global_disapprove(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let m = hold!(report { rules: "r2", notes: "n2" });
    let _ = rita.disapprove(&m, None).await?;

    same("items_global_disapprove", observe(Some(&m), Table::Reports).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn items_ungrouped(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let m = hold!(report { rules: "r2", name: "Other" });

    same("items_ungrouped", observe(Some(&m), Table::Reports).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn items_forced(_app: Application) -> laravel::Result<()> {
    let mut report = create!(Report { name: "R", rules: "r1", notes: "n1" }).await?;
    let mut m = hold!(report { rules: "r2", notes: "n2" });
    let _ = m.force_approval_update().await?;

    same("items_forced", observe(Some(&m), Table::Reports).await?).await;

    Ok(())
}

// ---- creations

async fn held_creation<M: approvals::GatesCreation>(value: Value) -> laravel::Result<Modification> {
    match approvals::create::<M>(common::input(value)).await? {
        Created::Held(modification) => Ok(modification),
        Created::Row(id) => panic!("the creation was not held: row {id}"),
    }
}

#[laravel::test(app = common::create)]
async fn deferred_approve(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let m =
        held_creation::<Deferred>(json!({"name": "N", "status": "x", "notes": null, "payload": {"k": "v"}})).await?;
    let held = observe(Some(&m), Table::Clients).await?;
    let _ = rita.approve(&m, None).await?;

    same("deferred_approve", json!({"held": held, "approved": observe(Some(&m), Table::Clients).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_reject(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let m = held_creation::<Deferred>(json!({"name": "N"})).await?;
    let _ = rita.disapprove(&m, None).await?;

    same("deferred_reject", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_dedupe(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let a = held_creation::<Deferred>(json!({"name": "N", "status": "x"})).await?;
    let b = held_creation::<Deferred>(json!({"status": "x", "name": "N"})).await?;
    let _ = rita.approve(&a, None).await?;
    let c = held_creation::<Deferred>(json!({"name": "N", "status": "x"})).await?;

    same("deferred_dedupe", json!({"same_request": a.id == b.id, "new_after_decided": c.id != a.id})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deferred_force(_app: Application) -> laravel::Result<()> {
    let mut m = held_creation::<Deferred>(json!({"name": "N"})).await?;
    let _ = m.force_approval_create().await?;

    same("deferred_force", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn draft_approve(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let m = held_creation::<Draft>(json!({"name": "N", "status": "x"})).await?;
    let held = observe(Some(&m), Table::Clients).await?;
    let _ = rita.approve(&m, None).await?;

    same("draft_approve", json!({"held": held, "approved": observe(Some(&m), Table::Clients).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn draft_reject(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let m = held_creation::<Draft>(json!({"name": "N"})).await?;
    let _ = rita.disapprove(&m, None).await?;

    same("draft_reject", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

// ---- forced requests, meta, operation id, recorded events

#[laravel::test(app = common::create)]
async fn force_approval_update(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let mut m = hold!(client { billing_address: "x" });
    let _ = m.force_approval_update().await?;
    let mut again = m.fresh().await?.expect("the modification");
    let _ = again.force_approval_update().await?;

    same("force_approval_update", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn meta_and_operation_id(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let first = scope(
        Options { operation_id: Some("op-1".into()), next_save: meta(json!({"ticket": 42})), ..gate_all() },
        async { update!(client { billing_address: "x" }).await },
    )
    .await
    .value;
    let first = held(first)?.expect("held");

    let audit = scope(
        Options { operation_id: Some("op-1".into()), next_save: meta(json!("photo")), ..Options::default() },
        async { update!(client { name: "Acme Inc" }).await },
    )
    .await;
    audit.value?;
    let audit = audit.last_modification.expect("an audit row");

    same(
        "meta_and_operation_id",
        json!({"held": observe(Some(&first), Table::Clients).await?, "audit": observe(Some(&audit), Table::Clients).await?}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn force_modification_gated(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;
    let held_by = async |meta: Option<Value>| -> laravel::Result<Modification> {
        let forced = scope(Options { next_save: NextSave { meta, ..NextSave::default() }, ..gate_all() }, async {
            force_modification(&client).await
        })
        .await
        .value?;
        let Forced::Held(modification) = forced else { panic!("held") };

        Ok(modification)
    };
    let first = held_by(Some(json!("photo"))).await?;
    let second = held_by(None).await?;

    same(
        "force_modification_gated",
        json!({"first": observe(Some(&first), Table::Clients).await?, "second_is_first": second.id == first.id}),
    )
    .await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn force_modification_direct(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;
    let forced = scope(Options { next_save: meta(json!("photo")), ..Options::default() }, async {
        force_modification(&client).await
    })
    .await
    .value?;
    let Forced::Recorded(modification) = forced else { panic!("recorded") };

    same("force_modification_direct", observe(Some(&modification), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn record_modification(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;
    let m = approvals::record_modification(
        &Subject::new("client", client.id),
        "attachment_added",
        vec![RecordedItem {
            key: "attachments.contract".into(),
            original: Value::Null,
            proposed: json!({"name": "c.pdf"}),
        }],
        Some(json!({"ip": "127.0.0.1"})),
        Some("op-9".into()),
        None,
    )
    .await?;

    same("record_modification", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn record_modification_binary(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;
    let m = approvals::record_modification(
        &Subject::new("client", client.id),
        "signature",
        vec![RecordedItem { key: "sig".into(), original: Value::Null, proposed: approvals::bytes(&[0xFE, 0xFF]) }],
        None,
        None,
        None,
    )
    .await?;

    same("record_modification_binary", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

// ---- typed columns

#[laravel::test(app = common::create)]
async fn dates(_app: Application) -> laravel::Result<()> {
    use laravel::time::civil::{date, datetime};

    let (rita, _) = reviewers().await?;
    let mut client =
        create!(Client { name: "D", starts_at: datetime(2025, 1, 2, 3, 4, 5, 0), starts_on: date(2025, 1, 2) }).await?;
    let m = hold!(client { starts_at: datetime(2025, 6, 7, 8, 9, 10, 0), starts_on: date(2025, 6, 7) });
    let held = observe(Some(&m), Table::Clients).await?;
    let _ = rita.approve(&m, None).await?;

    same("dates", json!({"held": held, "approved": observe(Some(&m), Table::Clients).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn decimal(_app: Application) -> laravel::Result<()> {
    use laravel::numeric::Decimal;

    // A SQLite column declares no scale, so there is none to write the value with. PHP's output comes from MySQL.
    if common::database_url().starts_with("sqlite") {
        return Ok(());
    }

    let (rita, _) = reviewers().await?;
    let mut client = create!(Client { name: "D", price: "10.50".parse::<Decimal>().unwrap() }).await?;
    let m = hold!(client { price: "19.99".parse::<Decimal>().unwrap() });
    let held = observe(Some(&m), Table::Clients).await?;
    let _ = rita.approve(&m, None).await?;

    same("decimal", json!({"held": held, "approved": observe(Some(&m), Table::Clients).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn binary(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut client = create!(Client { name: "B" }).await?;
    let m = hold!(client { blob_value: vec![0xFF_u8, 0xFE, 0x00, 0x01] });
    let held = observe(Some(&m), Table::Clients).await?;
    let _ = rita.approve(&m, None).await?;

    same("binary", json!({"held": held, "approved": observe(Some(&m), Table::Clients).await?})).await;
    assert_eq!(bytes64(&[0xFF, 0xFE, 0, 1]), json!({"__base64": "//4AAQ=="}));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn text_binary(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut client = create!(Client { name: "B" }).await?;
    let m = hold!(client { blob_value: b"plain text".to_vec() });
    let _ = rita.approve(&m, None).await?;

    same("text_binary", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn mergeable_concurrent(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut client = create!(Client { name: "S", extra: json!({"a": 1, "b": 1}) }).await?;
    let m = hold!(client { extra: json!({"a": 2, "b": 1}) });
    let mut other = Client::find(client.id).await?.expect("the row");
    update!(other { extra: json!({"a": 1, "b": 9}) }).await?;
    let _ = rita.approve(&m, None).await?;

    same("mergeable_concurrent", observe(Some(&m), Table::Clients).await?).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn full_save(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let created = create!(Client { name: "F", notes: "n" }).await?;
    let mut client = Client::find(created.id).await?.expect("the row");
    let result =
        scope(Options { full_save: true, ..gate_all() }, async { update!(client { billing_address: "x" }).await })
            .await
            .value;
    let m = held(result)?.expect("held");

    // Timestamps and the key are not comparable between runs, and PHP casts `extra` as schemaless: keep only what they say.
    let normalise = |mut observed: Value| {
        let diff = observed["modification"]["modifications"].as_object_mut().expect("a diff");
        for key in ["created_at", "updated_at", "id"] {
            let present = diff.contains_key(key);
            diff.insert(key.into(), json!(present));
        }
        diff.remove("extra");
        observed["modification"]["md5"] = Value::Null;
        observed
    };
    let mut ours = normalise(observe(Some(&m), Table::Clients).await?);

    let mut other = Client::find(client.id).await?.expect("the row");
    update!(other { name: "Renamed" }).await?;
    let _ = rita.approve(&m, None).await?;
    ours["approved"] = observe(Some(&m), Table::Clients).await?["rows"].clone();

    let mut theirs = php("full_save");
    theirs["modification"]["modifications"].as_object_mut().expect("a diff").remove("extra");
    theirs["rows"].as_array_mut().expect("rows")[0].as_object_mut().expect("a row").remove("extra");
    for row in theirs["approved"].as_array_mut().expect("rows") {
        row.as_object_mut().expect("a row").remove("extra");
    }
    for row in ours["approved"].as_array_mut().expect("rows") {
        row.as_object_mut().expect("a row").remove("extra");
    }
    ours["rows"].as_array_mut().expect("rows")[0].as_object_mut().expect("a row").remove("extra");

    pretty_assertions_eq("full_save", theirs, ours);

    Ok(())
}

// ---- typed JSON columns: a struct, a list and a map

fn settings(theme: &str, notifications: bool, link: Option<&str>) -> common::Settings {
    common::Settings { theme: theme.into(), notifications, link: link.map(Into::into) }
}

fn tags(items: &[&str]) -> laravel::db::Json<Vec<String>> {
    laravel::db::Json(items.iter().map(|item| (*item).to_owned()).collect())
}

fn scores(items: &[(&str, i64)]) -> laravel::db::Json<std::collections::BTreeMap<String, i64>> {
    laravel::db::Json(items.iter().map(|(key, value)| ((*key).to_owned(), *value)).collect())
}

#[laravel::test(app = common::create)]
async fn typed_struct_edit(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut document = create!(common::Document { name: "D", settings: settings("dark", true, None) }).await?;
    let m = hold!(document { settings: settings("light", true, None) });
    let held = observe(Some(&m), Table::Documents).await?;
    let _ = rita.approve(&m, None).await?;

    same("typed_struct_edit", json!({"held": held, "approved": observe(Some(&m), Table::Documents).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn typed_struct_from_null(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut document = create!(common::Document { name: "D" }).await?;
    let m = hold!(document { settings: settings("dark", false, Some("http://x/y")) });
    let held = observe(Some(&m), Table::Documents).await?;
    let _ = rita.approve(&m, None).await?;

    same("typed_struct_from_null", json!({"held": held, "approved": observe(Some(&m), Table::Documents).await?})).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn typed_struct_unicode(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut document = create!(common::Document { name: "D" }).await?;
    let m = hold!(document { settings: settings("ñandú", true, Some("https://a.b/c?d=e&f=g")) });
    let held = observe(Some(&m), Table::Documents).await?;
    let _ = rita.approve(&m, None).await?;

    same("typed_struct_unicode", json!({"held": held, "approved": observe(Some(&m), Table::Documents).await?})).await;

    Ok(())
}

macro_rules! typed_change {
    ($test:ident, $scenario:literal, $column:ident, $from:expr, $to:expr) => {
        #[laravel::test(app = common::create)]
        async fn $test(_app: Application) -> laravel::Result<()> {
            let (rita, _) = reviewers().await?;
            let mut document = create!(common::Document { name: "D", $column: $from }).await?;
            let m = hold!(document { $column: $to });
            let held = observe(Some(&m), Table::Documents).await?;
            let _ = rita.approve(&m, None).await?;

            same($scenario, json!({"held": held, "approved": observe(Some(&m), Table::Documents).await?})).await;

            Ok(())
        }
    };
}

typed_change!(typed_list_append, "typed_list_append", tags, tags(&["a", "b"]), tags(&["a", "b", "c"]));
typed_change!(typed_list_reorder, "typed_list_reorder", tags, tags(&["a", "b"]), tags(&["b", "a"]));
typed_change!(typed_list_empty, "typed_list_empty", tags, tags(&["a"]), tags(&[]));
typed_change!(
    typed_map_edit,
    "typed_map_edit",
    scores,
    scores(&[("x", 1), ("y", 2)]),
    scores(&[("x", 1), ("y", 3), ("z", 4)])
);
typed_change!(typed_map_remove, "typed_map_remove", scores, scores(&[("x", 1), ("y", 2)]), scores(&[("x", 1)]));

#[laravel::test(app = common::create)]
async fn typed_all_at_once(_app: Application) -> laravel::Result<()> {
    let (rita, _) = reviewers().await?;
    let mut document = create!(common::Document { name: "D" }).await?;
    let m = hold!(document { tags: tags(&["t"]), scores: scores(&[("k", 1)]), settings: settings("t", true, None) });
    let held = observe(Some(&m), Table::Documents).await?;
    let _ = rita.approve(&m, None).await?;

    same("typed_all_at_once", json!({"held": held, "approved": observe(Some(&m), Table::Documents).await?})).await;

    Ok(())
}
