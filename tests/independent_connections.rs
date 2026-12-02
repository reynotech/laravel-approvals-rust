//! Decisions racing on separate connections, which the rolled-back transaction of the other tests cannot do. These run on
//! the base test database itself: they apply pending migrations and leave their rows behind. SQLite is skipped.
//!
//! A caller's transaction that has already read something keeps, on MySQL, a snapshot older than what other connections
//! commit afterwards.

#![recursion_limit = "256"]

mod common;

use std::time::Duration;

use approvals::{Approver, Created, Modification, ModificationItem, create as gated_create, held};
use approvals::{ModificationId, Options, Outcome, Status};
use common::{Client, Deferred, Draft, Quorum, Report, Reviewer};
use futures_util::future::join_all;
use laravel::db;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use tokio::sync::Barrier;

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", common::database_url())
        .with_providers(|providers| {
            providers.add(
                approvals::ApprovalsBuilder::new()
                    .model::<Client>()
                    .model::<Report>()
                    .gating_model::<Quorum>()
                    .gating_model::<Deferred>()
                    .gating_model::<Draft>()
                    .provider(),
            );
            #[cfg(feature = "media")]
            providers.add(approvals::medialibrary::service_provider());
            providers.add(common::fixtures());
        })
        .create()
}

async fn reviewers<const N: usize>() -> laravel::Result<[Reviewer; N]> {
    let mut all = Vec::new();
    for _ in 0..N {
        all.push(create!(Reviewer { name: "r" }).await?);
    }

    Ok(all.try_into().expect("N reviewers"))
}

async fn quorum_change() -> laravel::Result<Modification> {
    let mut row = create!(Quorum { name: "q" }).await?;

    Ok(held(update!(row { billing_address: "1 Main St" }).await)?.expect("held"))
}

/// Run `first` in a transaction that read before `meanwhile` ran and committed on another connection.
async fn after_an_older_snapshot<T>(
    first: impl AsyncFnOnce() -> laravel::Result<T>,
    meanwhile: impl Future<Output = laravel::Result<()>>,
) -> laravel::Result<T> {
    let (read, committed) = (Barrier::new(2), Barrier::new(2));
    let outer = db::transaction(async |_tx| {
        db::table("reviewers").count().await?;
        read.wait().await;
        committed.wait().await;
        first().await
    });
    let other = async {
        read.wait().await;
        let result = meanwhile.await;
        committed.wait().await;
        result
    };
    let (outer, other) = tokio::join!(outer, other);
    other?;

    outer
}

async fn status(modification: &Modification) -> laravel::Result<Status> {
    Ok(modification.fresh().await?.expect("kept").status.expect("a status"))
}

#[laravel::test(app = app)]
async fn decisions_on_independent_connections(app: Application) -> laravel::Result<()> {
    if common::database_url().starts_with("sqlite") {
        return Ok(());
    }
    app.command("migrate").await.assert_successful();

    two_approvers_at_once_complete_the_quorum().await?;
    a_vote_committed_after_the_callers_snapshot_counts().await?;
    an_item_rejected_after_the_callers_snapshot_stays_rejected().await?;
    a_request_held_after_the_callers_snapshot_is_not_held_twice().await?;
    a_vote_repeated_after_the_callers_snapshot_stays_one_vote().await?;
    a_vote_withdrawn_after_the_callers_snapshot_is_cast_again().await?;
    identical_creations_at_once_are_held_once().await?;
    a_draft_deleted_meanwhile_is_not_created_again().await?;
    a_decision_picked_as_a_deadlock_victim_runs_again().await?;
    separate_changes_decided_inside_callers_transactions_do_not_block_each_other().await
}

async fn two_approvers_at_once_complete_the_quorum() -> laravel::Result<()> {
    for _ in 0..10 {
        let modification = quorum_change().await?;
        let [ana, bea] = reviewers().await?;
        let (first, second) = tokio::join!(ana.approve(&modification, None), bea.approve(&modification, None));

        assert!(first?.is_accepted() && second?.is_accepted());
        assert_eq!(status(&modification).await?, Status::Approved);
    }

    Ok(())
}

async fn a_vote_committed_after_the_callers_snapshot_counts() -> laravel::Result<()> {
    let modification = quorum_change().await?;
    let [ana, bea] = reviewers().await?;

    let voted = after_an_older_snapshot(async || Ok(ana.approve(&modification, None).await?.is_accepted()), async {
        assert!(bea.approve(&modification, None).await?.is_accepted());
        Ok(())
    })
    .await?;

    assert!(voted);
    assert_eq!(status(&modification).await?, Status::Approved, "quorum");

    Ok(())
}

async fn item(modification: &Modification, key: &str) -> laravel::Result<ModificationItem> {
    Ok(modification.items().await?.into_iter().find(|item| item.key == key).expect("an item"))
}

async fn an_item_rejected_after_the_callers_snapshot_stays_rejected() -> laravel::Result<()> {
    let mut report = create!(Report { name: "R" }).await?;
    let modification = held(update!(report { rules: "rejected", notes: "wanted" }).await)?.expect("held");
    let (rules, notes) = (item(&modification, "rules").await?, item(&modification, "notes").await?);
    let [ana, bea, carla] = reviewers().await?;
    assert!(carla.approve_item(&rules, None).await?.is_accepted());
    assert!(carla.approve_item(&notes, None).await?.is_accepted());

    let voted = after_an_older_snapshot(async || Ok(ana.approve(&modification, None).await?.is_accepted()), async {
        assert!(bea.disapprove_item(&rules, None).await?.is_accepted());
        Ok(())
    })
    .await?;

    assert!(voted);
    let row = Report::find(report.id).await?.expect("kept");
    assert_eq!((row.rules.as_deref(), row.notes.as_deref()), (None, Some("wanted")), "rejected item");
    assert_eq!(status(&modification).await?, Status::PartiallyResolved);

    Ok(())
}

async fn a_request_held_after_the_callers_snapshot_is_not_held_twice() -> laravel::Result<()> {
    let client = create!(Client { name: "Acme" }).await?;
    // Held and committed with the caller's transaction, which has to be asked for.
    let request = |mut client: Client| async move {
        let options = Options { allow_held_in_transaction: true, ..Options::default() };
        let saved = approvals::scope(options, async { update!(client { billing_address: "same" }).await }).await.value;
        Ok::<_, laravel::Error>(held(saved)?.expect("held").id)
    };

    let mut other = ModificationId(0);
    let first = after_an_older_snapshot(async || request(client.clone()).await, async {
        other = request(client.clone()).await?;
        Ok(())
    })
    .await?;

    assert_eq!(first, other, "duplicate request");
    assert_eq!(approvals::modifications_of(&approvals::Subject::of(&client)?).await?.len(), 1);

    Ok(())
}

async fn a_vote_repeated_after_the_callers_snapshot_stays_one_vote() -> laravel::Result<()> {
    let modification = quorum_change().await?;
    let [ana] = reviewers().await?;

    let voted =
        after_an_older_snapshot(async || Ok(ana.approve(&modification, Some("second")).await?.is_accepted()), async {
            assert!(ana.approve(&modification, Some("first")).await?.is_accepted());
            Ok(())
        })
        .await?;

    assert!(voted);
    let reasons: Vec<_> = modification.approvals().await?.into_iter().map(|vote| vote.reason).collect();
    assert_eq!(reasons, [Some("first".to_owned())], "repeated vote");
    assert_eq!(status(&modification).await?, Status::Pending);

    Ok(())
}

async fn a_vote_withdrawn_after_the_callers_snapshot_is_cast_again() -> laravel::Result<()> {
    let modification = quorum_change().await?;
    let [ana] = reviewers().await?;
    assert!(ana.approve(&modification, None).await?.is_accepted());

    let voted = after_an_older_snapshot(async || Ok(ana.approve(&modification, None).await?.is_accepted()), async {
        assert!(ana.disapprove(&modification, None).await?.is_accepted());
        Ok(())
    })
    .await?;

    assert!(voted);
    assert_eq!(modification.approvals().await?.len(), 1, "withdrawn vote");
    assert_eq!(modification.disapprovals().await?.len(), 0);

    Ok(())
}

/// A name no earlier run left in the database.
fn unique() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("after 1970").as_nanos()
}

async fn identical_creations_at_once_are_held_once() -> laravel::Result<()> {
    for round in 0..5 {
        let name = format!("raced {round} {}", unique());
        let input: common::NewDeferred = common::input(serde_json::json!({ "name": name }));

        let mut held = Vec::new();
        for result in join_all((0..6).map(|_| gated_create::<Deferred>(input.clone()))).await {
            match result? {
                Created::Held(modification) => held.push(modification.id),
                Created::Row(id) => panic!("row {id} was inserted"),
            }
        }

        held.dedup();
        assert_eq!(held.len(), 1, "one request, round {round}: {held:?}");

        // A draft inserts its row along with the request: one of each.
        let name = format!("raced draft {round} {}", unique());
        let input: common::NewDraft = common::input(serde_json::json!({ "name": name }));

        let mut held = Vec::new();
        for result in join_all((0..6).map(|_| gated_create::<Draft>(input.clone()))).await {
            match result? {
                Created::Held(modification) => held.push(modification.id),
                Created::Row(id) => panic!("row {id} was inserted"),
            }
        }

        held.dedup();
        assert_eq!(held.len(), 1, "one draft request, round {round}: {held:?}");
        let rows = db::table("clients").filter(db::col("name").eq(name.as_str())).count().await?;
        assert_eq!(rows, 1, "one draft row, round {round}");
    }

    Ok(())
}

async fn a_draft_deleted_meanwhile_is_not_created_again() -> laravel::Result<()> {
    let name = format!("draft {}", unique());
    let input = common::input(serde_json::json!({ "name": name }));
    let Created::Held(modification) = gated_create::<Draft>(input).await? else { panic!("not held") };
    let id = modification.modifiable_id.expect("a draft row");
    let [ana] = reviewers().await?;

    // The decision starts while the deletion is not committed yet, and goes on once it is.
    let (deleted, decided) = tokio::join!(
        db::transaction(async |_| {
            db::table("clients").filter(db::col("id").eq(id)).delete().await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok(())
        }),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            ana.approve(&modification, None).await
        }
    );
    deleted?;

    assert_eq!(decided?, Outcome::NotApplied, "the draft is gone");
    assert_eq!(db::table("clients").filter(db::col("name").eq(name.as_str())).count().await?, 0, "no row came back");

    Ok(())
}

async fn a_decision_picked_as_a_deadlock_victim_runs_again() -> laravel::Result<()> {
    let mut client = create!(Client { name: "Deadlock" }).await?;
    let modification = held(update!(client { billing_address: "1 Main St" }).await)?.expect("held");
    let [ana] = reviewers().await?;

    // The other transaction holds the row and then asks for the change: the reverse of the order of a decision. It writes
    // more first, so MySQL rolls back the decision.
    let (other, decided) = tokio::join!(
        db::transaction(async |_| {
            for _ in 0..50 {
                create!(Reviewer { name: "ballast" }).await?;
            }
            db::table("clients").filter(db::col("id").eq(client.id)).update(db::values! { status: "busy" }).await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
            Modification::query().filter(Modification::id.eq(modification.id)).lock_for_update().first().await?;
            Ok(())
        }),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            ana.approve(&modification, None).await
        }
    );
    other?;

    assert!(decided?.is_accepted(), "the decision ran again");
    assert_eq!(status(&modification).await?, Status::Approved);

    Ok(())
}

async fn separate_changes_decided_inside_callers_transactions_do_not_block_each_other() -> laravel::Result<()> {
    for _ in 0..5 {
        let mut changes = Vec::new();
        for _ in 0..6 {
            let [ana] = reviewers().await?;
            changes.push((quorum_change().await?, ana));
        }

        let results = join_all(changes.iter().map(|(modification, ana)| {
            db::transaction(async move |_tx| {
                db::table("reviewers").count().await?;
                Ok(ana.approve(modification, None).await?.is_accepted())
            })
        }))
        .await;

        for result in results {
            assert!(result?);
        }
    }

    Ok(())
}
