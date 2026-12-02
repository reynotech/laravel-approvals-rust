use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    if !tx.schema().has_table("modifications").await? {
        return Ok(());
    }

    let modifiable = ["modifiable_type", "modifiable_id"];
    let modifier = ["modifier_type", "modifier_id"];
    let pending = ["modifiable_type", "is_modification", "modifiable_id", "id"];

    let needs_modifiable = !tx.schema().has_index("modifications", modifiable).await?;
    let needs_modifier = !tx.schema().has_index("modifications", modifier).await?;
    let needs_pending = !tx.schema().has_index("modifications", pending).await?;

    if !needs_modifiable && !needs_modifier && !needs_pending {
        return Ok(());
    }

    tx.schema()
        .alter("modifications", |table| {
            if needs_modifiable {
                table.index(modifiable).name("approvals_modifiable_lookup_idx");
            }
            if needs_modifier {
                table.index(modifier).name("approvals_modifier_lookup_idx");
            }
            if needs_pending {
                table.index(pending).name("approvals_pending_lookup_idx");
            }
        })
        .await
}
