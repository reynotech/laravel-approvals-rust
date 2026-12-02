use laravel::db::{self, AnyTransaction, col};

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("modifications", |table| {
            table.string("flow").nullable().after("is_modification");
            table.string("status").nullable().after("flow");
            table.string("event_type").nullable().after("status");
            table.string("operation_id").nullable().after("event_type");
            table.json("context").nullable().after("operation_id");
            table.timestamp("occurred_at").nullable().after("context");
            table.index(["operation_id"]);
        })
        .await?;

    backfill_flow_and_status(tx).await?;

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

    for table in ["approvals", "disapprovals"] {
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
async fn backfill_flow_and_status(_tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    let rows = db::table("modifications").order_by("id").get::<Legacy>().await?;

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
