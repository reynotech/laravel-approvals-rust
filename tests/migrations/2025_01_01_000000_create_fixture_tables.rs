use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("clients", |table| {
            table.increments("id");
            table.string("name");
            table.string("status").default("draft");
            table.string("billing_address").nullable();
            table.json("rules").nullable();
            table.json("extra").nullable();
            table.json("payload").nullable();
            table.string("notes").nullable();
            table.decimal("price", 10, 2).nullable();
            table.binary("blob_value").nullable();
            table.boolean("approval_pending").default(false);
            table.date_time("starts_at").nullable();
            table.date("starts_on").nullable();
            table.timestamps();
        })
        .await?;

    tx.schema()
        .create("reports", |table| {
            table.increments("id");
            table.string("name");
            table.string("rules").nullable();
            table.string("notes").nullable();
            table.timestamps();
        })
        .await?;

    tx.schema()
        .create("documents", |table| {
            table.increments("id");
            table.string("name");
            table.json("settings").nullable();
            table.json("tags").nullable();
            table.json("scores").nullable();
            table.timestamps();
        })
        .await?;

    tx.schema()
        .create("profiles", |table| {
            table.increments("id");
            table.string("name");
            table.json("extra").nullable();
            table.timestamps();
        })
        .await?;

    tx.schema()
        .create("reviewers", |table| {
            table.increments("id");
            table.string("name");
            table.timestamps();
        })
        .await
}
