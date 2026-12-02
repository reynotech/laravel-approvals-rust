use std::collections::HashMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::db::{self, Value, Values, col};
use laravel::model::{__query, CreateBuilder, Model};
use serde_json::{Map, Value as Json};

use crate::diff::Write;
use crate::json::{json_to_value, stored_to_value, value_to_json};
use crate::subject::{key_from_i64, key_to_i64};
use crate::{Approvable, Error, GatesCreation, Policy, Result};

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

    pub(crate) fn json(&self, column: &str) -> Result<Option<Json>> {
        self.value(column).map(value_to_json).transpose()
    }
}

/// What the engine needs to know about a registered model, without knowing its type: decisions are made from a
/// [`Modification`](crate::Modification), which only records the morph name.
pub(crate) trait ModelHandle: Send + Sync {
    fn policy(&self) -> Policy;
    /// See [`require_default_connection`].
    fn require_default_connection(&self) -> Result<()>;
    fn draft_column(&self) -> Option<&'static str>;
    /// Whether it was registered with [`Approvals::register_gating`].
    fn is_gating(&self) -> bool;
    /// The timestamp every write of the model moves.
    fn updated_at(&self) -> Option<&'static str>;
    fn load(&self, id: i64, lock: bool) -> BoxFuture<'_, Result<Option<Row>>>;
    /// Write `writes` to the row, as an update that keeps `updated_at` in step.
    fn write<'a>(&'a self, row: &'a Row, writes: Vec<Write>) -> BoxFuture<'a, Result<()>>;
    /// Create the row of an approved creation through the model's input, dated from `occurred_at`.
    fn insert(
        &self,
        attributes: Map<String, Json>,
        occurred_at: Option<laravel::time::Timestamp>,
    ) -> BoxFuture<'_, Result<i64>>;
    fn delete(&self, id: i64) -> BoxFuture<'_, Result<()>>;
    fn set_flag<'a>(&'a self, id: i64, column: &'a str, flag: bool) -> BoxFuture<'a, Result<()>>;
}

/// Inserts a row from the attributes a creation holds, dated with the second argument.
type Creator = fn(Map<String, Json>, Option<laravel::time::Timestamp>) -> BoxFuture<'static, Result<i64>>;

pub(crate) struct Handle<M> {
    /// `None` for a model registered without creation approval.
    pub(crate) creator: Option<Creator>,
    pub(crate) draft: fn() -> Option<&'static str>,
    pub(crate) model: std::marker::PhantomData<fn() -> M>,
}

/// Refuse a model the approval tables cannot share a transaction with: its writes would not roll back with the decision,
/// and a lock on its row would not last.
pub(crate) fn require_default_connection<M: Model>() -> Result<()> {
    match M::META.connection {
        Some(name) if name != db::manager().default_connection_name() => {
            Err(Error::UnsupportedConnection(M::META.name.to_owned()))
        }
        _ => Ok(()),
    }
}

fn model_connection<M: Model>() -> Result<db::AnyConnection> {
    Ok(match M::META.connection {
        Some(name) => db::connection(name)?,
        None => db::default_connection()?,
    })
}

pub(crate) fn model_driver<M: Model>() -> Result<db::Driver> {
    Ok(model_connection::<M>()?.driver())
}

/// The columns of the model's table, as the database describes them.
pub(crate) async fn table_columns<M: Model>() -> Result<Vec<db::schema::Column>> {
    Ok(model_connection::<M>()?.schema().columns(M::META.table).await?)
}

fn builder_of<M: Model>() -> db::Builder {
    let table = db::table(M::META.table);
    match M::META.connection {
        Some(name) => table.connection(name),
        None => table,
    }
}

/// Reads the input back from the attributes a creation holds. Anything the input would drop is refused: it was asked for
/// and would not be written.
pub(crate) fn input_from<M: GatesCreation>(attributes: Map<String, Json>) -> Result<M::Input> {
    let invalid = |why: String| Error::InvalidData(format!("The held creation of [{}] {why}.", M::META.name));
    let held: Vec<String> =
        attributes.iter().filter(|(_, value)| !value.is_null()).map(|(name, _)| name.clone()).collect();
    let input: M::Input = serde_json::from_value(Json::Object(attributes))
        .map_err(|error| invalid(format!("does not fit its input: {error}")))?;
    let kept = serde_json::to_value(&input).map_err(|error| invalid(format!("cannot be serialized: {error}")))?;

    if let Some(dropped) = held.iter().find(|name| kept.get(name.as_str()).is_none()) {
        return Err(invalid(format!("sets [{dropped}], which its input does not have")));
    }

    Ok(input)
}

// A `dyn` future, as for the decisions: see `decide_modification`.
fn create_held<M: GatesCreation>(
    attributes: Map<String, Json>,
    occurred_at: Option<laravel::time::Timestamp>,
) -> BoxFuture<'static, Result<i64>> {
    Box::pin(async move {
        let mut builder = CreateBuilder::<M>::new().fill(input_from::<M>(attributes)?);
        if let Some(column) = M::approval_draft_column() {
            builder = builder.set(column, false);
        }
        let id = key_to_i64::<M>(M::META.key.get(&builder.await?))?;

        // The row dates from its request.
        if let (Some(stamp), Some(at)) = (M::META.created_at, occurred_at) {
            builder_of::<M>().filter(col(M::META.key.name()).eq(id)).update(Values::new().set(stamp.name, at)).await?;
        }

        Ok(id)
    })
}

impl<M: Approvable> ModelHandle for Handle<M> {
    fn policy(&self) -> Policy {
        M::policy()
    }

    fn require_default_connection(&self) -> Result<()> {
        require_default_connection::<M>()
    }

    fn draft_column(&self) -> Option<&'static str> {
        (self.draft)()
    }

    fn is_gating(&self) -> bool {
        self.creator.is_some()
    }

    fn updated_at(&self) -> Option<&'static str> {
        M::META.updated_at.map(|stamp| stamp.name)
    }

    fn load(&self, id: i64, lock: bool) -> BoxFuture<'_, Result<Option<Row>>> {
        Box::pin(async move {
            let key = key_from_i64::<M>(id)?;
            let query = __query::<M>().filter(M::META.key.eq(key));
            let query = if lock { query.lock_for_update() } else { query };

            Ok(query.first().await?.map(|model| Row {
                key: id,
                columns: M::META
                    .columns
                    .iter()
                    .map(|field| (field.name.to_owned(), (field.value)(&model).into_owned()))
                    .collect(),
            }))
        })
    }

    fn write<'a>(&'a self, row: &'a Row, writes: Vec<Write>) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if writes.is_empty() {
                return Ok(());
            }

            let mut values = Values::new();
            for Write { column, value, stored } in writes {
                let template = row
                    .value(&column)
                    .ok_or_else(|| Error::UnknownColumn { model: M::META.name.to_owned(), column: column.clone() })?;
                let converted =
                    if stored { stored_to_value(template, &value)? } else { json_to_value(template, &value)? };
                values = values.set(column, converted);
            }

            let key = key_from_i64::<M>(row.key)?;
            __query::<M>().filter(M::META.key.eq(key)).update_values(values).await?;

            Ok(())
        })
    }

    fn insert(
        &self,
        attributes: Map<String, Json>,
        occurred_at: Option<laravel::time::Timestamp>,
    ) -> BoxFuture<'_, Result<i64>> {
        match self.creator {
            Some(creator) => creator(attributes, occurred_at),
            None => Box::pin(async {
                Err(Error::InvalidConfiguration(format!(
                    "[{}] has a held creation but is not registered with `gating_model`.",
                    M::META.name
                )))
            }),
        }
    }

    fn delete(&self, id: i64) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            builder_of::<M>().filter(col(M::META.key.name()).eq(id)).delete().await?;
            Ok(())
        })
    }

    fn set_flag<'a>(&'a self, id: i64, column: &'a str, flag: bool) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            builder_of::<M>().filter(col(M::META.key.name()).eq(id)).update(Values::new().set(column, flag)).await?;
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

    /// Register a model, so decisions reach its rows.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfiguration`] when the morph name is registered already.
    pub fn register<M: Approvable>(self) -> Result<Self> {
        self.add(Handle::<M> { creator: None, draft: || None, model: std::marker::PhantomData })
    }

    /// Register a model whose creation can need approval: like [`register`](Self::register), and approved creations are
    /// inserted through its [`GatesCreation::Input`].
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfiguration`] when the morph name is registered already.
    pub fn register_gating<M: GatesCreation>(self) -> Result<Self> {
        self.add(Handle::<M> {
            creator: Some(create_held::<M>),
            draft: || M::approval_draft_column().map(|column| column.name()),
            model: std::marker::PhantomData,
        })
    }

    fn add<M: Approvable>(mut self, handle: Handle<M>) -> Result<Self> {
        if self.handles.insert(M::META.morph, Arc::new(handle)).is_some() {
            return Err(Error::InvalidConfiguration(format!(
                "The morph name [{}] is registered for approvals more than once.",
                M::META.morph
            )));
        }

        Ok(self)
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
}
