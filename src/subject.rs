use laravel::model::Model;
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// A model reference as the tables keep it: the morph name and the integer key. It identifies who made a change
/// (`modifier`), who voted (`approver`) and what a change belongs to (`modifiable`).
///
/// The morph name is the model's `#[model(morph = "..")]`, which defaults to the struct's name in snake case.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Subject {
    /// The morph name, such as `client`.
    pub morph: String,
    /// The integer key.
    pub id: i64,
}

impl Subject {
    /// A reference from its parts.
    #[must_use]
    pub fn new(morph: impl Into<String>, id: i64) -> Self {
        Self { morph: morph.into(), id }
    }

    /// A reference to a model.
    ///
    /// # Errors
    ///
    /// [`Error::UnsupportedKey`] when the model's key is not an integer.
    pub fn of<M: Model>(model: &M) -> Result<Self> {
        Ok(Self { morph: M::META.morph.to_owned(), id: key_to_i64::<M>(M::META.key.get(model))? })
    }
}

pub(crate) fn key_to_i64<M: Model>(key: &M::Key) -> Result<i64> {
    serde_json::to_value(key)
        .ok()
        .and_then(|value| value.as_i64())
        .ok_or_else(|| Error::UnsupportedKey(M::META.name.to_owned()))
}

pub(crate) fn key_from_i64<M: Model>(id: i64) -> Result<M::Key> {
    serde_json::from_value(serde_json::Value::from(id)).map_err(|_| Error::UnsupportedKey(M::META.name.to_owned()))
}
