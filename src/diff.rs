//! Building the diff a [`Modification`](crate::Modification) keeps, and applying it back.
//!
//! The diff is a map from column to `{ori, mod[, raw]}`, with the key names of [`DiffKeys`](crate::DiffKeys).

use serde_json::{Map, Value as Json};

use crate::json::is_wrapper;
use crate::{Config, Error, Policy, Result};

/// A column as an update sees it.
#[derive(Debug, Clone)]
pub(crate) struct Col {
    pub name: String,
    /// The value before the update, as JSON.
    pub old: Json,
    /// The value after the update, as JSON.
    pub new: Json,
}

impl Col {
    pub(crate) fn dirty(&self) -> bool {
        self.old != self.new
    }
}

pub(crate) struct Build<'a> {
    pub cols: &'a [Col],
    pub policy: &'a Policy,
    /// The column Eloquent maintains (`updated_at`): on its own it is a `touch()`, not a change to approve.
    pub updated_at: Option<&'a str>,
    /// A diff that will be written back also holds `raw` where `mod` is not exactly what a save stores.
    pub for_approval: bool,
    pub full_save: bool,
    pub only_in_update: bool,
    pub config: &'a Config,
}

fn object(json: &Json) -> Option<&Map<String, Json>> {
    json.as_object()
}

/// The top-level keys of `new` that are new or changed, and the keys `new` dropped.
fn merge_keys(old: &Map<String, Json>, new: &Map<String, Json>) -> (Vec<String>, Vec<String>) {
    let changed = new.iter().filter(|(key, value)| old.get(*key) != Some(*value)).map(|(key, _)| key.clone()).collect();
    let removed = old.keys().filter(|key| !new.contains_key(*key)).cloned().collect();

    (changed, removed)
}

fn pick(map: &Map<String, Json>, keys: impl Fn(&str) -> bool) -> Json {
    Json::Object(map.iter().filter(|(key, _)| keys(key)).map(|(key, value)| (key.clone(), value.clone())).collect())
}

fn is_mergeable(build: &Build<'_>, column: &str, old: &Json, new: &Json) -> bool {
    build.policy.mergeable.contains(&column) && object(old).is_some() && object(new).is_some()
}

fn row(build: &Build<'_>, col: &Col) -> Map<String, Json> {
    let keys = &build.config.diff_keys;
    let mut row = Map::new();

    if is_mergeable(build, &col.name, &col.old, &col.new) {
        let (old, new) = (object(&col.old).unwrap_or(&Map::new()).clone(), object(&col.new).unwrap_or(&Map::new()).clone());
        let (changed, removed) = merge_keys(&old, &new);

        row.insert(keys.original.clone(), pick(&old, |key| changed.iter().chain(&removed).any(|k| k == key)));
        row.insert(keys.modified.clone(), pick(&new, |key| changed.iter().any(|k| k == key)));

        // A merge writes only what changed, leaving alone what changed since the request, unless it has to drop a key or
        // only the order changed: only writing the whole value can do those.
        if build.for_approval && (!removed.is_empty() || changed.is_empty()) {
            row.insert(keys.stored.clone(), col.new.clone());
        }

        return row;
    }

    row.insert(keys.original.clone(), col.old.clone());
    row.insert(keys.modified.clone(), col.new.clone());

    // Bytes that are not text keep their stored form.
    if build.for_approval && is_wrapper(&col.new) {
        row.insert(keys.stored.clone(), col.new.clone());
    }

    row
}

/// The diff of an update of an existing row.
pub(crate) fn build(build: &Build<'_>) -> Map<String, Json> {
    let tracked = |col: &Col| build.for_approval || !build.policy.no_track_modification.contains(&col.name.as_str());
    let dirty: Vec<&Col> = build.cols.iter().filter(|col| col.dirty()).collect();

    if build.full_save {
        if build.only_in_update && dirty.is_empty() {
            return Map::new();
        }

        // Every column on record: untouched ones hold the same value on both sides, which is how approving knows to leave
        // them alone.
        return build
            .cols
            .iter()
            .filter(|col| tracked(col))
            .map(|col| {
                if col.dirty() {
                    (col.name.clone(), Json::Object(row(build, col)))
                } else {
                    let mut untouched = row(build, &Col { new: col.old.clone(), ..col.clone() });
                    untouched.remove(&build.config.diff_keys.stored);
                    (col.name.clone(), Json::Object(untouched))
                }
            })
            .collect();
    }

    // On its own, the timestamp is a touch(). Set alongside other changes, it was set on purpose.
    if dirty.len() == 1 && build.updated_at == Some(dirty[0].name.as_str()) {
        return Map::new();
    }

    dirty.into_iter().filter(|col| tracked(col)).map(|col| (col.name.clone(), Json::Object(row(build, col)))).collect()
}

/// The diff of a row about to be created: every attribute, from nothing.
pub(crate) fn creation(attributes: &Map<String, Json>, config: &Config) -> Map<String, Json> {
    let keys = &config.diff_keys;
    let mut sorted: Vec<_> = attributes.iter().collect();
    // The same creation is the same request, in whatever order its attributes were set.
    sorted.sort_by(|a, b| a.0.cmp(b.0));

    sorted
        .into_iter()
        .map(|(name, value)| {
            let mut row = Map::new();
            row.insert(keys.original.clone(), Json::Null);
            row.insert(keys.modified.clone(), value.clone());
            if is_wrapper(value) {
                row.insert(keys.stored.clone(), value.clone());
            }
            (name.clone(), Json::Object(row))
        })
        .collect()
}

/// `$model->set($path, $value)` on a JSON object: a dotted path writes into nested objects.
#[cfg(feature = "schemaless")]
pub(crate) fn set_path(target: &mut Json, path: &str, value: Json) {
    let mut schemaless = schemaless_attributes::Schemaless::from_value(std::mem::take(target));
    schemaless.set(path, value);
    *target = schemaless.to_value();
}

#[cfg(not(feature = "schemaless"))]
pub(crate) fn set_path(target: &mut Json, path: &str, value: Json) {
    let mut current = target;
    let mut parts = path.split('.').peekable();

    while let Some(part) = parts.next() {
        if !current.is_object() {
            *current = Json::Object(Map::new());
        }
        let map = current.as_object_mut().expect("just made an object");

        if parts.peek().is_none() {
            map.insert(part.to_owned(), value);
            return;
        }

        current = map.entry(part.to_owned()).or_insert_with(|| Json::Object(Map::new()));
    }
}

/// The values a diff writes: `(column, json)` pairs. `current` reads the column of the row being changed, when there is
/// one: a creation has no row to merge into. Applies a legacy-shaped diff, touching only the columns present in it.
///
/// # Errors
///
/// A row of the diff that is not an object.
pub(crate) fn writes(
    diff: &Map<String, Json>,
    current: Option<&dyn Fn(&str) -> Option<Json>>,
    policy: &Policy,
    config: &Config,
) -> Result<Vec<(String, Json)>> {
    let keys = &config.diff_keys;
    let mut writes = Vec::new();

    for (column, change) in diff {
        let change = change.as_object().ok_or_else(|| Error::logic(format!("The diff row of [{column}] is not an object.")))?;

        if let Some(stored) = change.get(&keys.stored) {
            writes.push((column.clone(), stored.clone()));
            continue;
        }

        let original = change.get(&keys.original).unwrap_or(&Json::Null);
        let proposed = change.get(&keys.modified).ok_or_else(|| Error::logic(format!("The diff row of [{column}] has no `{}`.", keys.modified)))?;

        // Unchanged on both sides, as every untouched column of a full save: writing it back would undo whatever
        // changed the column since the request was made.
        if current.is_some() && original == proposed {
            continue;
        }

        let existing = current.and_then(|read| read(column));
        let merge = policy.mergeable.contains(&column.as_str())
            && proposed.is_object()
            && existing.as_ref().is_some_and(Json::is_object);

        if merge {
            let mut merged = existing.unwrap_or(Json::Null);
            for (key, value) in proposed.as_object().into_iter().flatten() {
                set_path(&mut merged, key, value.clone());
            }
            writes.push((column.clone(), merged));
        } else {
            writes.push((column.clone(), proposed.clone()));
        }
    }

    Ok(writes)
}

/// An item's proposed values in the shape of a whole diff.
pub(crate) fn item_to_diff(
    original: Option<&Json>,
    proposed: Option<&Json>,
    parent: &Json,
    config: &Config,
) -> Map<String, Json> {
    let keys = &config.diff_keys;
    let mut diff = Map::new();

    for (column, value) in proposed.and_then(Json::as_object).into_iter().flatten() {
        let mut row = Map::new();
        row.insert(keys.original.clone(), original.and_then(|o| o.get(column)).cloned().unwrap_or(Json::Null));
        row.insert(keys.modified.clone(), value.clone());

        if let Some(stored) = parent.get(column).and_then(|row| row.get(&keys.stored)) {
            row.insert(keys.stored.clone(), stored.clone());
        }

        diff.insert(column.clone(), Json::Object(row));
    }

    diff
}
