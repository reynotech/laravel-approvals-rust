//! Each table is guarded with `has_table`, so this migration does nothing for an application that already had an
//! equivalent `modifications`, `approvals` and `disapprovals` schema (for example the one `reynotech/laravel-approvals`
//! created in PHP). The next migration then applies on top.

use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    if !tx.schema().has_table("modifications").await? {
        tx.schema()
            .create("modifications", |table| {
                table.increments("id");
                table.boolean("is_modification").default(true);
                table.nullable_morphs("modifiable");
                table.nullable_morphs("modifier");
                table.boolean("active").default(true);
                table.boolean("is_update").default(true);
                table.integer("approvers_required").default(1);
                table.integer("disapprovers_required").default(1);
                table.string("md5");
                table.json("modifications");
                table.json("meta").nullable();
                table.timestamps();
                table.soft_deletes();
            })
            .await?;
    }

    for (name, vote) in [("approvals", "approver"), ("disapprovals", "disapprover")] {
        if tx.schema().has_table(name).await? {
            continue;
        }

        tx.schema()
            .create(name, |table| {
                table.increments("id");
                table.integer("modification_id").unsigned();
                table.morphs(vote);
                table.text("reason").nullable();
                table.timestamps();
                table.soft_deletes();

                table
                    .foreign(["modification_id"])
                    .references("modifications", ["id"])
                    .cascade_on_delete();
            })
            .await?;
    }

    Ok(())
}
