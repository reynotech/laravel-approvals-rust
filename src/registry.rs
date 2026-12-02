use std::collections::HashMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::db::{self, Value, Values, col};
use laravel::model::{Model, __query};
use serde_json::Value as Json;

use crate::json::{json_to_value, template_for_type, value_to_json};
use crate::subject::{key_from_i64, key_to_i64};
use crate::{Approvable, Error, Policy, Result};

/// A row of a registered model as its columns hold it.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub(crate) key: i64,
    pub(crate) columns: Vec<(String, Value<'static>)>,
}

impl Row {
    pub(crate) fn value(&self, column: &str) -> Option<&Value<'static>> {
        self.columns.iter().find(|(name, _)| name == column).map(|(_, value)| value)
    }

    pub(crate) fn json(&self, column: &str) -> Option<Json> {
        self.value(column).and_then(|value| value_to_json(value).ok())
    }
}

/// What the engine needs to know about a registered model, without knowing its type: decisions are made from a
/// [`Modification`](crate::Modification), which only records the morph name.
pub(crate) trait ModelHandle: Send + Sync {
    fn name(&self) -> &'static str;
    fn morph(&self) -> &'static str;
    fn policy(&self) -> Policy;
    fn draft_column(&self) -> String;
    fn updated_at(&self) -> Option<&'static str>;
    fn created_at(&self) -> Option<&'static str>;
    fn load(&self, id: i64, lock: bool) -> BoxFuture<'_, Result<Option<Row>>>;
    /// Write `writes` to the row, as an update that keeps `updated_at` in step.
    fn write<'a>(&'a self, row: &'a Row, writes: Vec<(String, Json)>) -> BoxFuture<'a, Result<()>>;
    /// Insert a row from `writes`, with timestamps from `occurred_at`.
    fn insert(&self, writes: Vec<(String, Json)>, occurred_at: Option<laravel::time::Timestamp>) -> BoxFuture<'_, Result<i64>>;
    fn delete(&self, id: i64) -> BoxFuture<'_, Result<()>>;
    fn set_flag<'a>(&'a self, id: i64, column: &'a str, flag: bool) -> BoxFuture<'a, Result<()>>;
}

pub(crate) struct Handle<M> {
    pub(crate) draft: fn() -> String,
    pub(crate) model: std::marker::PhantomData<fn() -> M>,
}

fn builder<M: Model>() -> db::Builder {
    let table = db::table(M::META.table);
    match M::META.connection {
        Some(name) => table.connection(name),
        None => table,
    }
}

impl<M: Approvable> ModelHandle for Handle<M> {
    fn name(&self) -> &'static str {
        M::META.name
    }

    fn morph(&self) -> &'static str {
        M::META.morph
    }

    fn policy(&self) -> Policy {
        M::policy()
    }

    fn draft_column(&self) -> String {
        (self.draft)()
    }

    fn updated_at(&self) -> Option<&'static str> {
        M::META.updated_at.map(|stamp| stamp.name)
    }

    fn created_at(&self) -> Option<&'static str> {
        M::META.created_at.map(|stamp| stamp.name)
    }

    fn load(&self, id: i64, lock: bool) -> BoxFuture<'_, Result<Option<Row>>> {
        Box::pin(async move {
            let key = key_from_i64::<M>(id)?;
            let query = __query::<M>().filter(M::META.key.eq(key));
            let query = if lock { query.lock_for_update() } else { query };

            Ok(query.first().await?.map(|model| Row {
                key: id,
                columns: M::META.columns.iter().map(|field| (field.name.to_owned(), (field.value)(&model).into_owned())).collect(),
            }))
        })
    }

    fn write<'a>(&'a self, row: &'a Row, writes: Vec<(String, Json)>) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if writes.is_empty() {
                return Ok(());
            }

            let mut values = Values::new();
            for (column, json) in writes {
                let template = row
                    .value(&column)
                    .ok_or_else(|| Error::logic(format!("The model [{}] has no column [{column}].", M::META.name)))?;
                values = values.set(column, json_to_value(template, &json)?);
            }

            let key = key_from_i64::<M>(row.key)?;
            __query::<M>().filter(M::META.key.eq(key)).update_values(values).await?;

            Ok(())
        })
    }

    fn insert(&self, writes: Vec<(String, Json)>, occurred_at: Option<laravel::time::Timestamp>) -> BoxFuture<'_, Result<i64>> {
        Box::pin(async move {
            let connection = match M::META.connection {
                Some(name) => db::connection(name)?,
                None => db::default_connection()?,
            };
            let columns = connection.schema().columns(M::META.table).await?;
            let template = |name: &str| {
                columns.iter().find(|column| column.name == name).map(|column| template_for_type(&column.type_name))
            };

            let mut values = Values::new();
            let mut set: Vec<String> = Vec::new();

            for (column, json) in &writes {
                let template = template(column)
                    .ok_or_else(|| Error::logic(format!("The model [{}] has no column [{column}].", M::META.name)))?;
                values = values.set(column, json_to_value(&template, json)?);
                set.push(column.clone());
            }

            let now = laravel::now().timestamp();
            if let Some(stamp) = M::META.created_at.map(|s| s.name).filter(|name| !set.iter().any(|s| s == name)) {
                values = values.set(stamp, Value::Timestamp(Some(occurred_at.unwrap_or(now))));
            }
            if let Some(stamp) = M::META.updated_at.map(|s| s.name).filter(|name| !set.iter().any(|s| s == name)) {
                values = values.set(stamp, Value::Timestamp(Some(now)));
            }

            Ok(builder::<M>().insert_get_id(values, M::META.key.name()).await?)
        })
    }

    fn delete(&self, id: i64) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            builder::<M>().filter(col(M::META.key.name()).eq(id)).delete().await?;
            Ok(())
        })
    }

    fn set_flag<'a>(&'a self, id: i64, column: &'a str, flag: bool) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            builder::<M>().filter(col(M::META.key.name()).eq(id)).update(Values::new().set(column, flag)).await?;
            Ok(())
        })
    }
}

/// The models registered for approvals, by morph name: resolved from the container as a singleton.
///
/// A [`Modification`](crate::Modification) records only the morph name of its model, so a decision finds the model's
/// rows through this registry, as PHP resolves the class from the morph map.
#[derive(Clone, Default)]
pub struct Approvals {
    handles: HashMap<&'static str, Arc<dyn ModelHandle>>,
}

impl Approvals {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a model, so decisions and creations reach its rows.
    #[must_use]
    pub fn register<M: Approvable>(mut self) -> Self {
        let draft = || crate::Config::from_app().creation.draft_column;
        self.handles.insert(M::META.morph, Arc::new(Handle::<M> { draft, model: std::marker::PhantomData }));
        self
    }

    /// Register a model whose creation can need approval: like [`register`](Self::register), and the draft column of the
    /// model is [`GatesCreation::approval_draft_column`](crate::GatesCreation::approval_draft_column).
    #[must_use]
    pub fn register_gating<M: crate::GatesCreation>(mut self) -> Self {
        self.handles.insert(
            M::META.morph,
            Arc::new(Handle::<M> { draft: <M as crate::GatesCreation>::approval_draft_column, model: std::marker::PhantomData }),
        );
        self
    }

    /// The registry of the running application.
    ///
    /// # Errors
    ///
    /// When the service provider is not registered.
    pub async fn resolve() -> Result<Self> {
        let inject = laravel::resolve::<Self>().await?;
        Ok((*inject).clone())
    }

    pub(crate) fn handle(&self, morph: &str) -> Result<&Arc<dyn ModelHandle>> {
        self.handles.get(morph).ok_or_else(|| Error::UnknownModel(morph.to_owned()))
    }

    pub(crate) fn key<M: Model>(key: &M::Key) -> Result<i64> {
        key_to_i64::<M>(key)
    }
}
