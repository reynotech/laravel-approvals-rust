//! A database the PHP package migrated, taken over by this crate. The tables come from the statements the package's own
//! migrations run (`tests/oracle/schema_*.json`, see `SchemaTest.php`).
//!
//! Each test makes a database of its own next to the test one, and drops it when it passes.

#![recursion_limit = "256"]

mod common;

use approvals::{Approver, Created, Modification, Outcome, Status, create as gated_create, held};
use common::{Client, Deferred, Report, Reviewer, input};
use laravel::db::{self, sqlx::AssertSqlSafe};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const PHP_MIGRATIONS: [&str; 3] = [
    "2024_01_01_000000_create_approvals_tables",
    "2024_01_02_000000_add_flow_and_modification_items",
    "2024_01_03_000000_add_approval_lookup_indexes",
];

fn app(url: &str) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", url.to_owned())
        .with_providers(|providers| {
            providers.add(
                approvals::ApprovalsBuilder::new()
                    .model::<Client>()
                    .model::<Report>()
                    .gating_model::<Deferred>()
                    .provider(),
            );
            #[cfg(feature = "media")]
            providers.add(approvals::medialibrary::service_provider());
            providers.add(common::fixtures());
        })
        .create()
}

async fn sql(statement: String) -> laravel::Result<()> {
    db::default_connection()?.query(AssertSqlSafe(statement)).unprepared().await?;

    Ok(())
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime")
}

/// Run `test` on an empty database of its own.
fn on_a_new_database(name: &str, test: impl AsyncFnOnce(Application, &'static str)) {
    let base = common::database_url();
    let name = format!("approvals_php_{name}_{}", std::process::id());

    runtime().block_on(async {
        if base.starts_with("sqlite") {
            let file = std::env::temp_dir().join(format!("{name}.sqlite"));
            let _ = std::fs::remove_file(&file);
            test(app(&format!("sqlite://{}?mode=rwc", file.display())), "sqlite").await;
            std::fs::remove_file(&file).expect("the database file");
            return;
        }

        let driver = if base.starts_with("postgres") { "pgsql" } else { "mysql" };
        let (server, _) = base.rsplit_once('/').expect("a database in the URL");
        let admin = app(&base);
        admin
            .scope(async || {
                sql(format!("DROP DATABASE IF EXISTS {name}")).await.expect("dropped");
                sql(format!("CREATE DATABASE {name}")).await.expect("created");
            })
            .await;

        test(app(&format!("{server}/{name}")), driver).await;

        // PostgreSQL refuses while a connection of the test's pool is still open.
        let force = if driver == "pgsql" { " WITH (FORCE)" } else { "" };
        admin.scope(async || sql(format!("DROP DATABASE {name}{force}")).await.expect("dropped")).await;
    });
}

/// The tables as the PHP package leaves them, and its three migrations recorded when `recorded`.
async fn migrated_by_php(driver: &str, recorded: bool) -> laravel::Result<()> {
    let statements: Vec<String> = serde_json::from_str(match driver {
        "sqlite" => include_str!("oracle/schema_sqlite.json"),
        "pgsql" => include_str!("oracle/schema_pgsql.json"),
        _ => include_str!("oracle/schema_mysql.json"),
    })
    .expect("a list of statements");

    for statement in statements {
        sql(statement).await?;
    }

    if recorded {
        db::default_connection()?
            .schema()
            .create("migrations", |table| {
                table.increments("id");
                table.string("migration");
                table.integer("batch");
            })
            .await?;
        for migration in PHP_MIGRATIONS {
            db::table("migrations").insert(db::values! { migration: migration, batch: 1 }).await?;
        }
    }

    Ok(())
}

/// A request PHP held before the switch, on the client with key 1.
async fn held_by_php() -> laravel::Result<()> {
    let diff: Value = json!({"name": {"ori": "Acme", "mod": "Acme Inc"}});
    let now = laravel::now().timestamp();
    db::table("modifications")
        .insert(
            db::Values::new()
                .set("is_modification", true)
                .set("flow", "approval")
                .set("status", "pending")
                .set("modifiable_type", "client")
                .set("modifiable_id", 1_i64)
                .set("active", true)
                .set("is_update", true)
                .set("approvers_required", 1)
                .set("disapprovers_required", 1)
                .set("md5", "from php")
                .set("modifications", db::Value::json(diff))
                .set("created_at", now)
                .set("updated_at", now),
        )
        .await?;

    Ok(())
}

async fn everything_works_after_migrating(app: &Application) -> laravel::Result<()> {
    held_by_php().await?;
    app.command("migrate").await.assert_successful();

    let rita = create!(Reviewer { name: "Rita" }).await?;
    let omar = create!(Reviewer { name: "Omar" }).await?;

    // The request that was waiting, read with the column types PHP gave the tables.
    let mut client = create!(Client { name: "Acme" }).await?;
    assert_eq!(client.id, 1);
    let waiting = Modification::query().first().await?.expect("the PHP request");
    assert_eq!(rita.approve(&waiting, None).await?, Outcome::Approved);
    assert_eq!(Client::find(1).await?.expect("kept").name, "Acme Inc");

    // A held update and its audit trail.
    let held_change = held(update!(client { billing_address: "1 Main St" }).await)?.expect("held");
    assert_eq!(rita.approve(&held_change, None).await?, Outcome::Approved);
    assert_eq!(held_change.approvals().await?.len(), 1);
    let mut client = Client::find(1).await?.expect("kept");
    update!(client { name: "Acme Ltd" }).await?;

    // Items, with votes on each.
    let mut report = create!(Report { name: "R" }).await?;
    let partial = held(update!(report { rules: "new", notes: "new" }).await)?.expect("held");
    let items = partial.items().await?;
    assert_eq!(rita.approve_item(&items[0], None).await?, Outcome::Counted);
    assert_eq!(omar.approve_item(&items[0], None).await?, Outcome::Approved);
    assert_eq!(rita.disapprove_item(&items[1], None).await?, Outcome::Rejected);
    assert_eq!(partial.fresh().await?.expect("kept").status, Some(Status::PartiallyResolved));

    // A deferred creation, once.
    let request = || gated_create::<Deferred>(input(json!({"name": "new"})));
    let (Created::Held(first), Created::Held(second)) = (request().await?, request().await?) else { panic!("held") };
    assert_eq!(first.id, second.id);
    assert_eq!(rita.disapprove(&first, None).await?, Outcome::Rejected);

    Ok(())
}

// A Laravel application: PHP's `migrations` table records the three it shares by name, so only the new one runs.
#[test]
fn a_database_with_the_php_migrations_recorded() {
    on_a_new_database("recorded", async |app, driver| {
        app.scope(async || {
            migrated_by_php(driver, true).await.expect("the PHP tables");
            everything_works_after_migrating(&app).await.expect("migrated");

            let ours = db::table("migrations").filter(db::col("batch").gt(1)).count().await.expect("counted");
            assert!(ours >= 1, "the new migration ran");
            let repeated = db::table("migrations")
                .filter(db::col("migration").eq(PHP_MIGRATIONS[0]))
                .count()
                .await
                .expect("counted");
            assert_eq!(repeated, 1, "PHP's were not run again");
        })
        .await;
    });
}

// The same tables with no record of how they got there: every migration runs over them.
#[test]
fn a_database_with_the_tables_and_no_record() {
    on_a_new_database("unrecorded", async |app, driver| {
        app.scope(async || {
            migrated_by_php(driver, false).await.expect("the PHP tables");
            everything_works_after_migrating(&app).await.expect("migrated");
        })
        .await;
    });
}
