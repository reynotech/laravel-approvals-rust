mod common;

use approvals::{Flow, NextSave, Status};
use common::meta;
use std::sync::Arc;

use approvals::{Approver, Options, Subject, held, scope};
use common::{Client, DeleteOnApprove, DeleteOnReject, NoWrite, Quorum, Reviewer, gate_all};
use laravel::model::{create, update};
use laravel::numeric::Decimal;
use laravel::testing::prelude::*;
use serde_json::json;

async fn reviewer(name: &str) -> laravel::Result<Reviewer> {
    create!(Reviewer { name: name }).await
}

async fn reload(client: &Client) -> laravel::Result<Client> {
    Ok(Client::find(client.id).await?.expect("the row exists"))
}

#[laravel::test(app = common::create)]
async fn a_gated_update_is_held_and_applied_once_approved(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let rita = reviewer("Rita").await?;

    let modification = held(update!(client { billing_address: "1 Main St" }).await)?.expect("the change was held");

    assert_eq!(modification.status, Some(Status::Pending));
    assert_eq!(modification.flow, Some(Flow::Approval));
    assert!(modification.active && modification.is_modification && modification.is_update);
    assert_eq!(modification.modifications["billing_address"], json!({"ori": null, "mod": "1 Main St"}));
    assert_eq!(modification.modifiable(), Some(Subject::new("client", client.id)));
    assert_eq!(reload(&client).await?.billing_address, None);
    // The instance is the row again, not the held change.
    assert_eq!(client.billing_address, None);

    assert!(rita.approve(&modification, Some("looks right")).await?.is_accepted());

    assert_eq!(reload(&client).await?.billing_address.as_deref(), Some("1 Main St"));
    let decided = modification.fresh().await?.unwrap();
    assert_eq!(decided.status, Some(Status::Approved));
    assert!(!decided.active);
    assert_eq!(decided.approvals().await?.len(), 1);
    assert_eq!(decided.approvals().await?[0].reason.as_deref(), Some("looks right"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_update_without_gating_saves_directly_and_records_an_audit_row(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    assert!(held(update!(client { name: "Acme Inc" }).await)?.is_none());

    assert_eq!(reload(&client).await?.name, "Acme Inc");

    let rows = approvals::modifications_of(&Subject::new("client", client.id)).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].flow, Some(Flow::Direct));
    assert_eq!(rows[0].status, Some(Status::Applied));
    assert!(!rows[0].active && !rows[0].is_modification);
    assert_eq!(rows[0].modifications, json!({"name": {"ori": "Acme", "mod": "Acme Inc"}}));
    assert_eq!(rows[0].approvers_required, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_touch_and_an_untracked_column_leave_no_audit_row(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    // `notes` is in `no_track_modification`.
    update!(client { notes: "private" }).await?;

    assert!(approvals::modifications_of(&Subject::new("client", client.id)).await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn resubmitting_a_pending_change_keeps_the_original_request(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    let first = held(update!(client { billing_address: "1 Main St" }).await)?.unwrap();
    // The instance keeps the values the held save gave it: read the row again to send the same change.
    let mut client = reload(&client).await?;
    let again = scope(Options { next_save: meta(json!({"late": true})), ..Options::default() }, async {
        held(update!(client { billing_address: "1 Main St" }).await)
    })
    .await;
    let again = again.value?.unwrap();

    assert_eq!(first.id, again.id);
    assert_eq!(again.meta, None);
    assert_eq!(approvals::modifications_of(&Subject::new("client", client.id)).await?.len(), 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_required_votes_come_from_the_policy(_app: Application) -> laravel::Result<()> {
    let mut quorum = create!(Quorum { name: "Acme" }).await?;
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);

    let modification = held(scope(gate_all(), async { update!(quorum { notes: "x" }).await }).await.value)?.unwrap();
    assert_eq!((modification.approvers_required, modification.disapprovers_required), (2, 2));

    assert!(rita.approve(&modification, None).await?.is_accepted());
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Pending));
    assert_eq!(Quorum::find(quorum.id).await?.unwrap().notes, None);
    assert_eq!(modification.approvers_remaining().await?, 1);

    // Voting again adds no second vote.
    assert!(rita.approve(&modification, Some("another reason")).await?.is_accepted());
    assert_eq!(modification.approvers_remaining().await?, 1);
    assert_eq!(modification.fresh().await?.unwrap().approvals().await?[0].reason, None);

    assert!(omar.approve(&modification, None).await?.is_accepted());
    assert_eq!(Quorum::find(quorum.id).await?.unwrap().notes.as_deref(), Some("x"));
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Approved));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn reaching_the_required_disapprovals_rejects_and_the_rejection_is_final(
    _app: Application,
) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);

    let modification = held(update!(client { billing_address: "1 Main St" }).await)?.unwrap();

    assert!(rita.disapprove(&modification, Some("no")).await?.is_accepted());

    let rejected = modification.fresh().await?.unwrap();
    assert_eq!(rejected.status, Some(Status::Rejected));
    assert!(!rejected.active);
    assert_eq!(reload(&client).await?.billing_address, None);

    // A rejection is final: send the change again to retry it.
    assert!(!omar.approve(&rejected, None).await?.is_accepted());
    assert_eq!(reload(&client).await?.billing_address, None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_approver_can_switch_sides_while_the_change_is_undecided(_app: Application) -> laravel::Result<()> {
    let mut quorum = create!(Quorum { name: "Acme" }).await?;
    let rita = reviewer("Rita").await?;

    let modification = held(scope(gate_all(), async { update!(quorum { notes: "x" }).await }).await.value)?.unwrap();

    assert!(rita.disapprove(&modification, None).await?.is_accepted());
    assert_eq!(modification.disapprovers_remaining().await?, 1);

    assert!(rita.approve(&modification, None).await?.is_accepted());
    assert_eq!(modification.disapprovers_remaining().await?, 2);
    assert_eq!(modification.approvers_remaining().await?, 1);
    assert_eq!(rita.disapprovals().await?.len(), 0);
    assert_eq!(rita.approvals().await?.len(), 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_approved_change_and_an_audit_row_take_no_more_votes(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);

    let modification = held(update!(client { billing_address: "1 Main St" }).await)?.unwrap();
    assert!(rita.approve(&modification, None).await?.is_accepted());

    assert!(!omar.approve(&modification, None).await?.is_accepted());
    assert!(!omar.disapprove(&modification, None).await?.is_accepted());

    update!(client { name: "Acme Inc" }).await?;
    let audit = approvals::modifications_of(&Subject::new("client", client.id))
        .await?
        .into_iter()
        .find(|row| row.flow == Some(Flow::Direct))
        .unwrap();
    assert!(!omar.approve(&audit, None).await?.is_accepted());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn an_unauthorized_approver_takes_no_vote(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let guest = create!(common::Guest { name: "Gus" }).await?;
    let modification = held(update!(client { billing_address: "1 Main St" }).await)?.unwrap();

    assert!(!guest.approve(&modification, None).await?.is_accepted());
    assert_eq!(modification.approvals().await?.len(), 0);
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Pending));

    // The same model can still reject.
    assert!(guest.disapprove(&modification, None).await?.is_accepted());
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Rejected));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_change_to_a_deleted_model_cannot_be_approved_but_can_be_rejected(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let (rita, omar) = (reviewer("Rita").await?, reviewer("Omar").await?);

    let modification = held(update!(client { billing_address: "1 Main St" }).await)?.unwrap();
    client.delete().await?;

    assert!(!rita.approve(&modification, None).await?.is_accepted());
    assert_eq!(modification.fresh().await?.unwrap().approvals().await?.len(), 0);

    assert!(omar.disapprove(&modification, None).await?.is_accepted());
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Rejected));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn update_when_approved_false_only_marks_the_change_as_approved(_app: Application) -> laravel::Result<()> {
    let mut row = create!(NoWrite { name: "Acme" }).await?;
    let rita = reviewer("Rita").await?;

    let modification = held(update!(row { billing_address: "1 Main St" }).await)?.unwrap();
    assert!(rita.approve(&modification, None).await?.is_accepted());

    assert_eq!(NoWrite::find(row.id).await?.unwrap().billing_address, None);
    assert_eq!(modification.fresh().await?.unwrap().status, Some(Status::Approved));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_modification_can_be_deleted_instead_of_closed(_app: Application) -> laravel::Result<()> {
    let mut approve = create!(DeleteOnApprove { name: "A" }).await?;
    let mut reject = create!(DeleteOnReject { name: "B" }).await?;
    let rita = reviewer("Rita").await?;

    let on_approve = held(update!(approve { billing_address: "x" }).await)?.unwrap();
    assert!(rita.approve(&on_approve, None).await?.is_accepted());
    assert!(on_approve.fresh().await?.is_none());
    assert_eq!(DeleteOnApprove::find(approve.id).await?.unwrap().billing_address.as_deref(), Some("x"));

    let on_reject = held(update!(reject { billing_address: "y" }).await)?.unwrap();
    assert!(rita.disapprove(&on_reject, None).await?.is_accepted());
    assert!(on_reject.fresh().await?.is_none());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn json_columns_are_kept_and_written_whole(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme", rules: json!({"a": 1, "b": 2}) }).await?;
    let rita = reviewer("Rita").await?;

    let modification =
        held(scope(gate_all(), async { update!(client { rules: json!({"a": 1}) }).await }).await.value)?.unwrap();
    // PHP keeps what a JSON column would store, as text, in `raw`.
    assert_eq!(
        modification.modifications["rules"],
        json!({"ori": {"a": 1, "b": 2}, "mod": {"a": 1}, "raw": "{\"a\":1}"})
    );

    assert!(rita.approve(&modification, None).await?.is_accepted());
    assert_eq!(reload(&client).await?.rules, Some(json!({"a": 1})));

    // Clearing the column is a whole replacement too. The instance is the row as it was: read it again after the approval.
    let mut client = reload(&client).await?;
    let clearing =
        held(scope(gate_all(), async { update!(client { rules: None::<serde_json::Value> }).await }).await.value)?
            .unwrap();
    assert_eq!(clearing.modifications["rules"], json!({"ori": {"a": 1}, "mod": null}));
    assert!(rita.approve(&clearing, None).await?.is_accepted());
    assert_eq!(reload(&client).await?.rules, None);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_mergeable_column_keeps_only_the_sub_keys_that_changed(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme", extra: json!({"keep": 1, "change": "a", "drop": true}) }).await?;
    let rita = reviewer("Rita").await?;

    let modification = held(
        scope(gate_all(), async { update!(client { extra: json!({"keep": 1, "change": "b", "added": [1]}) }).await })
            .await
            .value,
    )?
    .unwrap();

    assert_eq!(
        modification.modifications["extra"],
        json!({"ori": {"change": "a", "drop": true}, "mod": {"change": "b", "added": [1]}, "raw": "{\"keep\":1,\"change\":\"b\",\"added\":[1]}"})
    );

    assert!(rita.approve(&modification, None).await?.is_accepted());
    assert_eq!(reload(&client).await?.extra, Some(json!({"keep": 1, "change": "b", "added": [1]})));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_merge_leaves_alone_what_changed_since_the_request(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme", extra: json!({"a": 1, "b": 1}) }).await?;
    let rita = reviewer("Rita").await?;

    let modification =
        held(scope(gate_all(), async { update!(client { extra: json!({"a": 2, "b": 1}) }).await }).await.value)?
            .unwrap();
    assert_eq!(modification.modifications["extra"], json!({"ori": {"a": 1}, "mod": {"a": 2}}));

    // Another change lands first, on another key.
    let mut concurrent = reload(&client).await?;
    update!(concurrent { extra: json!({"a": 1, "b": 9}) }).await?;

    assert!(rita.approve(&modification, None).await?.is_accepted());
    assert_eq!(reload(&client).await?.extra, Some(json!({"a": 2, "b": 9})));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn decimals_timestamps_and_bytes_survive_the_diff(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let rita = reviewer("Rita").await?;
    let price: Decimal = "19.99".parse()?;

    let modification = held(
        scope(gate_all(), async {
            update!(client { price: price, blob_value: vec![0xff_u8, 0xfe, 0x00, 0x01] }).await
        })
        .await
        .value,
    )?
    .unwrap();

    assert_eq!(modification.modifications["price"], json!({"ori": null, "mod": "19.99"}));
    assert_eq!(
        modification.modifications["blob_value"],
        json!({"ori": null, "mod": {"__base64": "//4AAQ=="}, "raw": {"__base64": "//4AAQ=="}})
    );

    assert!(rita.approve(&modification, None).await?.is_accepted());
    let saved = reload(&client).await?;
    assert_eq!(saved.price, Some("19.99".parse()?));
    assert_eq!(saved.blob_value, Some(vec![0xff, 0xfe, 0x00, 0x01]));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_modifier_meta_and_operation_id_come_from_the_scope(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;
    let author = reviewer("Ana").await?;

    let scoped = scope(
        Options {
            next_save: meta(json!({"ticket": 42})),
            operation_id: Some("op-1".into()),
            modifier: Some(Subject::of(&author)?),
            ..Options::default()
        },
        async {
            let held_one = held(update!(client { billing_address: "1 Main St" }).await)?;
            // `meta` covers the next save only.
            let direct = held(update!(client { name: "Acme Inc" }).await)?;
            Ok::<_, laravel::Error>((held_one, direct))
        },
    )
    .await;

    let (pending, direct) = scoped.value?;
    let pending = pending.unwrap();
    assert!(direct.is_none());
    assert_eq!(pending.meta, Some(json!({"ticket": 42})));
    assert_eq!(pending.operation_id.as_deref(), Some("op-1"));
    assert_eq!(pending.modifier_subject(), Some(Subject::of(&author)?));
    assert_eq!(scoped.last_modification.map(|m| m.flow), Some(Some(Flow::Direct)));

    let audit = approvals::modifications_of(&Subject::new("client", client.id)).await?;
    let audit = audit.iter().find(|row| row.flow == Some(Flow::Direct)).unwrap();
    assert_eq!(audit.meta, None);
    assert_eq!(audit.operation_id.as_deref(), Some("op-1"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn forcing_a_modification_with_nothing_changed_records_it(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    // Not forced: nothing to hold, saved as usual with no row.
    assert!(held(scope(gate_all(), async { update!(client { name: "Acme" }).await }).await.value)?.is_none());
    assert!(approvals::modifications_of(&Subject::new("client", client.id)).await?.is_empty());

    // An update that changes nothing never reaches the hook, so forcing it is its own call.
    let options = Options { next_save: meta(json!("photo")), ..Options::default() };
    let forced = scope(options, async { approvals::force_modification(&client).await }).await;
    let approvals::Forced::Recorded(audit) = forced.value? else { panic!("an applied audit row") };
    assert_eq!(audit.status, Some(Status::Applied));
    assert_eq!(audit.modifications, json!([]));
    assert_eq!(audit.meta, Some(json!(["photo"])));

    // With the gate saying yes it is held, and a second request is the first one.
    let first = scope(gate_all(), async { approvals::force_modification(&client).await }).await.value?;
    let approvals::Forced::Held(first) = first else { panic!("held") };
    // PHP's empty array: `[]`.
    assert_eq!(first.modifications, json!([]));
    let second = scope(gate_all(), async { approvals::force_modification(&client).await }).await.value?;
    let approvals::Forced::Held(second) = second else { panic!("held") };
    assert_eq!(first.id, second.id);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_forced_approval_update_skips_the_gate_for_one_save(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    let options =
        Options { next_save: NextSave { force_approval_update: true, ..NextSave::default() }, ..Options::default() };
    let outcome = scope(options, async {
        let first = held(update!(client { billing_address: "1 Main St" }).await)?;
        let second = held(update!(client { billing_address: "2 Main St" }).await)?;
        Ok::<_, laravel::Error>((first, second))
    })
    .await;

    let (first, second) = outcome.value?;
    assert!(first.is_none(), "the forced save went through");
    assert!(second.is_some(), "the next one is held again");
    assert_eq!(reload(&client).await?.billing_address.as_deref(), Some("1 Main St"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn no_save_modifications_skips_the_audit_row(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    scope(Options { no_save_modifications: true, ..Options::default() }, async {
        update!(client { name: "Acme Inc" }).await
    })
    .await
    .value?;

    assert!(approvals::modifications_of(&Subject::new("client", client.id)).await?.is_empty());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_full_save_records_every_column_and_approving_it_leaves_the_untouched_ones_alone(
    _app: Application,
) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme", notes: "n" }).await?;
    let rita = reviewer("Rita").await?;

    let options = Options { full_save: true, ..gate_all() };
    let modification =
        held(scope(options, async { update!(client { billing_address: "1 Main St" }).await }).await.value)?.unwrap();

    let diff = modification.modifications.as_object().unwrap();
    assert!(diff.len() > 5);
    assert_eq!(diff["name"], json!({"ori": "Acme", "mod": "Acme"}));
    assert_eq!(diff["billing_address"], json!({"ori": null, "mod": "1 Main St"}));

    let mut concurrent = reload(&client).await?;
    update!(concurrent { name: "Renamed" }).await?;

    assert!(rita.approve(&modification, None).await?.is_accepted());
    let saved = reload(&client).await?;
    assert_eq!(saved.name, "Renamed");
    assert_eq!(saved.billing_address.as_deref(), Some("1 Main St"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_forced_approval_applies_a_pending_change_with_no_votes(_app: Application) -> laravel::Result<()> {
    let mut client = create!(Client { name: "Acme" }).await?;

    let mut modification = held(update!(client { billing_address: "1 Main St" }).await)?.unwrap();
    let _ = modification.force_approval_update().await?;

    assert_eq!(modification.status, Some(Status::Approved));
    assert_eq!(reload(&client).await?.billing_address.as_deref(), Some("1 Main St"));
    assert_eq!(modification.approvals().await?.len(), 0);

    // A decided one is left alone.
    let mut again = modification.clone();
    let _ = again.force_approval_update().await?;
    assert_eq!(again.status, Some(Status::Approved));

    assert!(modification.force_approval_create().await.is_err());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn record_modification_documents_an_event_without_gating_it(_app: Application) -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;

    let recorded = approvals::record_modification(
        &Subject::of(&client)?,
        "attachment_added",
        vec![approvals::RecordedItem {
            key: "attachments.contract".into(),
            original: json!(null),
            proposed: json!({"name": "c.pdf"}),
        }],
        Some(json!({"ip": "127.0.0.1"})),
        Some("op-9".into()),
        None,
    )
    .await?;

    assert_eq!(recorded.flow, Some(Flow::Direct));
    assert_eq!(recorded.status, Some(Status::Applied));
    assert_eq!(recorded.event_type.as_deref(), Some("attachment_added"));
    assert_eq!(recorded.operation_id.as_deref(), Some("op-9"));
    assert_eq!(recorded.context, Some(json!({"ip": "127.0.0.1"})));
    assert_eq!(recorded.modifications, json!({"attachments.contract": {"ori": null, "mod": {"name": "c.pdf"}}}));
    assert_eq!((recorded.approvers_required, recorded.disapprovers_required), (0, 0));
    assert!(recorded.occurred_at.is_some());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_diff_keys_come_from_the_configuration(_app: Application) -> laravel::Result<()> {
    let app = common::configure()
        .with_config(|config, _| {
            let approvals = config.section_mut::<approvals::Config>();
            approvals.diff_keys.original = "before".into();
            approvals.diff_keys.modified = "after".into();
        })
        .create();

    app.scope(async || {
        laravel::db::transaction(async |_| {
            let mut client = create!(Client { name: "Acme" }).await?;
            let rita = reviewer("Rita").await?;

            let in_transaction = approvals::Options { allow_held_in_transaction: true, ..Default::default() };
            let saved =
                approvals::scope(in_transaction, async { update!(client { billing_address: "x" }).await }).await.value;
            let modification = held(saved)?.unwrap();
            assert_eq!(modification.modifications["billing_address"], json!({"before": null, "after": "x"}));

            assert!(rita.approve(&modification, None).await?.is_accepted());
            assert_eq!(reload(&client).await?.billing_address.as_deref(), Some("x"));

            Ok::<_, laravel::Error>(())
        })
        .await
    })
    .await?;

    let _ = Arc::new(());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_merged_sub_key_holding_a_dot_is_a_name_not_a_path(_app: Application) -> laravel::Result<()> {
    let rita = create!(Reviewer { name: "Rita" }).await?;
    let mut client =
        create!(Client { name: "Acme", extra: json!({"acme.com": 1, "a@b.mx": {"x": 1}, "kept": 1}) }).await?;
    let next = json!({"acme.com": 2, "a@b.mx": {"x": 2}, "kept": 1, "new.key": true});

    let modification =
        held(scope(gate_all(), async { update!(client { extra: next.clone() }).await }).await.value)?.unwrap();
    assert!(rita.approve(&modification, None).await?.is_accepted());

    assert_eq!(reload(&client).await?.extra, Some(next));

    Ok(())
}
