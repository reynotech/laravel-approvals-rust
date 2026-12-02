//! Constraints the database holds on its own, and what a decision looks rows up by. Every step is guarded.
//!
//! `pending_key` is filled while a deferred creation waits, so the same request cannot be held twice; `vote_key` gives
//! each approver one vote per decision. Both are nullable and unique: rows written before, or by another writer, keep them
//! empty and collide with nothing.

use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for (table, key) in [("modifications", "pending_key"), ("approvals", "vote_key"), ("disapprovals", "vote_key")] {
        if !tx.schema().has_table(table).await? {
            continue;
        }

        // The package reads these tables as soft deleting ones, which a schema of the application's own may not be.
        if !tx.schema().has_column(table, "deleted_at").await? {
            tx.schema()
                .alter(table, |table| {
                    table.soft_deletes();
                })
                .await?;
        }

        if !tx.schema().has_column(table, key).await? {
            tx.schema()
                .alter(table, |table| {
                    table.string(key).nullable();
                    table.unique([key]);
                })
                .await?;
        }
    }

    // MySQL indexes a foreign key by itself; PostgreSQL and SQLite do not.
    for table in ["approvals", "disapprovals"] {
        if !tx.schema().has_table(table).await? {
            continue;
        }

        let indexes = tx.schema().indexes(table).await?;
        if !indexes.iter().any(|index| index.columns.first().is_some_and(|column| column == "modification_id")) {
            tx.schema()
                .alter(table, |table| {
                    table.index(["modification_id"]);
                })
                .await?;
        }
    }

    Ok(())
}
