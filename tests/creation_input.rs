//! A gated creation is a model create from a typed input: at once, as a draft, or once approved.

mod common;

use approvals::{
    Approvable, Approver, Created, CreationMode, Error, GatesCreation, Outcome, create as gated_create, not_draft,
    only_drafts,
};
use common::{Client, Reviewer};
use laravel::db::{self, col};
use laravel::model::{Column, Draft, Hooks, create, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Its hook writes down what it saw.
macro_rules! hooked {
    ($model:ident, $input:ident, $morph:literal, $mode:expr) => {
        #[model(hooks, table = "clients", morph = $morph)]
        pub struct $model {
            pub id: i64,
            pub name: String,
            pub notes: Option<String>,
            #[default]
            pub approval_pending: bool,
            pub created_at: Option<Timestamp>,
            pub updated_at: Option<Timestamp>,
        }

        impl Hooks for $model {
            async fn creating(draft: &mut Draft<Self>) -> laravel::Result<()> {
                let name = draft.get($model::name).cloned().unwrap_or_default();
                let hidden = draft.get($model::approval_pending).copied();
                draft.set($model::notes, Some(format!("{name} {hidden:?}")));

                Ok(())
            }
        }

        impl Approvable for $model {}

        #[derive(Clone, Serialize, Deserialize, laravel::model::Fill)]
        #[fills($model)]
        pub struct $input {
            pub name: String,
        }

        impl GatesCreation for $model {
            type Input = $input;

            fn requires_approval_on_create(input: &$input) -> bool {
                input.name != "plain"
            }

            fn approval_creation_mode() -> CreationMode {
                $mode
            }

            fn approval_draft_column() -> Option<Column<Self, bool>> {
                Some($model::approval_pending)
            }
        }
    };
}

hooked!(Later, NewLater, "later", CreationMode::Deferred);
hooked!(Hidden, NewHidden, "hidden", CreationMode::Draft);

/// Draft mode, and nowhere to mark a draft.
#[model(table = "clients", morph = "unmarked")]
pub struct Unmarked {
    pub id: i64,
    pub name: String,
}

impl Approvable for Unmarked {}

#[derive(Clone, Serialize, Deserialize, laravel::model::Fill)]
#[fills(Unmarked)]
pub struct NewUnmarked {
    pub name: String,
}

impl GatesCreation for Unmarked {
    type Input = NewUnmarked;

    fn requires_approval_on_create(_input: &NewUnmarked) -> bool {
        true
    }

    fn approval_creation_mode() -> CreationMode {
        CreationMode::Draft
    }
}

/// Its input serializes a name that is not a column.
#[model(table = "clients", morph = "misnamed")]
pub struct Misnamed {
    pub id: i64,
    pub name: String,
}

impl Approvable for Misnamed {}

#[derive(Clone, Serialize, Deserialize, laravel::model::Fill)]
#[fills(Misnamed)]
pub struct NewMisnamed {
    #[fill(column = "name")]
    pub title: String,
}

impl GatesCreation for Misnamed {
    type Input = NewMisnamed;

    fn requires_approval_on_create(_input: &NewMisnamed) -> bool {
        true
    }
}

fn app() -> Application {
    common::configure_with(
        |builder| {
            builder
                .gating_model::<Later>()
                .gating_model::<Hidden>()
                .gating_model::<Unmarked>()
                .gating_model::<Misnamed>()
        },
        true,
    )
    .create()
}

fn held(created: Created) -> approvals::Modification {
    match created {
        Created::Held(modification) => modification,
        Created::Row(id) => panic!("row {id} was inserted"),
    }
}

async fn reviewer() -> laravel::Result<Reviewer> {
    create!(Reviewer { name: "Rita" }).await
}

#[laravel::test(app = app)]
async fn a_direct_creation_runs_the_hook(_app: Application) -> laravel::Result<()> {
    let Created::Row(id) = gated_create::<Later>(NewLater { name: "plain".into() }).await? else { panic!("held") };

    let row = Later::find(id).await?.expect("inserted");
    assert_eq!(row.notes.as_deref(), Some("plain Some(false)"));

    Ok(())
}

#[laravel::test(app = app)]
async fn a_deferred_creation_runs_the_hook_when_approved(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let modification = held(gated_create::<Later>(NewLater { name: "Acme".into() }).await?);
    assert_eq!(Later::query().count().await?, 0);

    assert_eq!(rita.approve(&modification, None).await?, Outcome::Approved);

    let id = modification.fresh().await?.expect("kept").modifiable_id.expect("a row");
    assert_eq!(Later::find(id).await?.expect("inserted").notes.as_deref(), Some("Acme Some(false)"));

    Ok(())
}

#[laravel::test(app = app)]
async fn the_hook_of_a_draft_sees_that_it_is_one(_app: Application) -> laravel::Result<()> {
    let modification = held(gated_create::<Hidden>(NewHidden { name: "Acme".into() }).await?);

    let row = Hidden::find(modification.modifiable_id.expect("a row")).await?.expect("inserted");
    assert!(row.approval_pending);
    assert_eq!(row.notes.as_deref(), Some("Acme Some(true)"));
    assert_eq!(Hidden::query().filter(only_drafts::<Hidden>()?).count().await?, 1);
    assert_eq!(Hidden::query().filter(not_draft::<Hidden>()?).filter(Hidden::id.eq(row.id)).count().await?, 0);

    Ok(())
}

// A request edited in the database, or written by another application: what the input does not have is not dropped
// in silence.
#[laravel::test(app = app)]
async fn a_held_creation_with_more_than_its_input_is_not_approved(_app: Application) -> laravel::Result<()> {
    let rita = reviewer().await?;
    let modification = held(gated_create::<Later>(NewLater { name: "Acme".into() }).await?);
    let diff = json!({"name": {"ori": null, "mod": "Acme"}, "notes": {"ori": null, "mod": "smuggled"}});
    db::table("modifications")
        .filter(col("id").eq(modification.id))
        .update(db::Values::new().set("modifications", db::Value::json(diff)))
        .await?;

    let decided = rita.approve(&modification, None).await;

    assert!(matches!(decided, Err(Error::InvalidData(_))), "{decided:?}");
    assert_eq!(Later::query().count().await?, 0);
    assert_eq!(modification.approvals().await?.len(), 0);

    Ok(())
}

#[laravel::test(app = app)]
async fn inputs_that_cannot_be_held_are_refused_at_the_request(_app: Application) -> laravel::Result<()> {
    let unmarked = gated_create::<Unmarked>(NewUnmarked { name: "A".into() }).await;
    assert!(matches!(unmarked, Err(Error::InvalidConfiguration(_))), "{unmarked:?}");

    let misnamed = gated_create::<Misnamed>(NewMisnamed { title: "A".into() }).await;
    assert!(matches!(&misnamed, Err(Error::UnknownColumn { column, .. }) if column == "title"), "{misnamed:?}");

    assert_eq!(approvals::Modification::query().count().await?, 0);

    Ok(())
}

// Registered with `model`, a held creation could never be inserted.
#[laravel::test(app = registered_without_creation)]
async fn a_creation_of_a_model_not_registered_for_it_is_refused(_app: Application) -> laravel::Result<()> {
    let refused = gated_create::<Later>(NewLater { name: "Acme".into() }).await;

    assert!(matches!(refused, Err(Error::InvalidConfiguration(_))), "{refused:?}");
    assert_eq!(approvals::Modification::query().count().await?, 0);

    Ok(())
}

fn registered_without_creation() -> Application {
    common::configure_with(|builder| builder.model::<Later>(), true).create()
}

// Outside the context the settings would silently be the defaults, which can show drafts.
#[test]
fn the_draft_filters_need_the_application() {
    assert!(matches!(not_draft::<Client>(), Err(Error::NoApplication)));
    assert!(matches!(only_drafts::<Client>(), Err(Error::NoApplication)));
}
