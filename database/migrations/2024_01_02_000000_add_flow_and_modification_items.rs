//! Every step is guarded: a database the PHP package already migrated may hold all of it, or part of it, without this
//! migration being recorded as run.

use laravel::db::{self, AnyTransaction, col};

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    let mut missing = Vec::new();
    for column in ["flow", "status", "event_type", "operation_id", "context", "occurred_at"] {
        if !tx.schema().has_column("modifications", column).await? {
            missing.push(column);
        }
    }

    if !missing.is_empty() {
        tx.schema()
            .alter("modifications", |table| {
                let missing = |column| missing.contains(&column);
                if missing("flow") {
                    table.string("flow").nullable().after("is_modification");
                }
                if missing("status") {
                    table.string("status").nullable().after("flow");
                }
                if missing("event_type") {
                    table.string("event_type").nullable().after("status");
                }
                if missing("operation_id") {
                    table.string("operation_id").nullable().after("event_type");
                }
                if missing("context") {
                    table.json("context").nullable().after("operation_id");
                }
                if missing("occurred_at") {
                    table.timestamp("occurred_at").nullable().after("context");
                }
            })
            .await?;
    }

    if !tx.schema().has_index("modifications", ["operation_id"]).await? {
        tx.schema().alter("modifications", |table| { table.index(["operation_id"]); }).await?;
    }

    backfill_flow_and_status().await?;

    if !tx.schema().has_table("modification_items").await? {
        tx.schema()
            .create("modification_items", |table| {
                table.increments("id");
                table.integer("modification_id").unsigned();
                table.string("key");
                table.json("original").nullable();
                table.json("proposed").nullable();
                table.string("status").default("pending");
                table.integer("approvers_required").default(1);
                table.integer("disapprovers_required").default(1);
                table.json("context").nullable();
                table.timestamp("occurred_at").nullable();
                table.timestamps();

                table
                    .foreign(["modification_id"])
                    .references("modifications", ["id"])
                    .cascade_on_delete();
                table.unique(["modification_id", "key"]);
                table.index(["status"]);
                table.index(["modification_id", "status"]);
            })
            .await?;
    }

    for table in ["approvals", "disapprovals"] {
        if tx.schema().has_column(table, "modification_item_id").await? {
            continue;
        }

        tx.schema()
            .alter(table, |table| {
                table.integer("modification_item_id").unsigned().nullable().after("modification_id");
                table.index(["modification_item_id"]);
            })
            .await?;
    }

    Ok(())
}

#[derive(laravel::db::FromRow)]
struct Legacy {
    id: i64,
    is_modification: bool,
    active: bool,
    disapprovers_required: i64,
}

/// Existing rows only have `active` and `is_modification`: derive `flow` and `status` from them (and, for resolved
/// rows, from the vote counts), so an installation that pre-dates this migration keeps working with no manual fix.
/// Rows that already have a flow are left as they are.
async fn backfill_flow_and_status() -> laravel::Result<()> {
    let rows = db::table("modifications").filter(col("flow").is_null()).order_by("id").get::<Legacy>().await?;

    for Legacy { id, is_modification, active, disapprovers_required } in rows {
        let (flow, status) = if !is_modification {
            ("direct", "applied")
        } else if active {
            ("approval", "pending")
        } else {
            let disapprovals = db::table("disapprovals")
                .filter(col("modification_id").eq(id) & col("deleted_at").is_null())
                .count()
                .await? as i64;

            ("approval", if disapprovals >= disapprovers_required.max(1) { "rejected" } else { "approved" })
        };

        db::table("modifications")
            .filter(col("id").eq(id))
            .update(db::values! { flow: flow, status: status })
            .await?;
    }

    Ok(())
}
