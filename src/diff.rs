//! Building the diff a [`Modification`](crate::Modification) keeps, and applying it back.
//!
//! The diff is a map from column to `{ori, mod[, raw]}`, with the key names of [`DiffKeys`](crate::DiffKeys).

use serde_json::{Map, Value as Json};

use crate::json::{is_wrapper, php_json_encode};
use crate::{Config, Error, Policy, Result};

/// What a column stores, as far as the diff cares: PHP keeps a JSON column as text and bytes as a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Plain,
    Json,
    Binary,
    /// A `date` column: PHP stores it with a time, `Y-m-d 00:00:00`.
    Date,
}

/// A column as an update sees it.
#[derive(Debug, Clone)]
pub(crate) struct Col {
    pub name: String,
    pub kind: Kind,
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

/// A mergeable column as a map of sub-keys. An empty schemaless attribute is `[]` or null in PHP's JSON, and still a map
/// there: `null` only before a change, since a column set to null is replaced, not merged.
fn sub_keys(json: &Json, null_is_empty: bool) -> Option<Map<String, Json>> {
    match json {
        Json::Object(map) => Some(map.clone()),
        Json::Array(items) if items.is_empty() => Some(Map::new()),
        Json::Null if null_is_empty => Some(Map::new()),
        _ => None,
    }
}

/// The top-level keys of `new` that are new or changed, and the keys `new` dropped.
fn merge_keys(old: &Map<String, Json>, new: &Map<String, Json>) -> (Vec<String>, Vec<String>) {
    let changed = new.iter().filter(|(key, value)| old.get(*key) != Some(*value)).map(|(key, _)| key.clone()).collect();
    let removed = old.keys().filter(|key| !new.contains_key(*key)).cloned().collect();

    (changed, removed)
}

fn pick(map: &Map<String, Json>, keys: impl Fn(&str) -> bool) -> Map<String, Json> {
    map.iter().filter(|(key, _)| keys(key)).map(|(key, value)| (key.clone(), value.clone())).collect()
}

fn is_mergeable(build: &Build<'_>, column: &str, old: &Json, new: &Json) -> bool {
    build.policy.mergeable.contains(&column) && sub_keys(old, true).is_some() && sub_keys(new, false).is_some()
}

/// An empty list of keys is PHP's `[]`, which is also how an empty map is stored.
fn map_or_empty_list(map: Map<String, Json>) -> Json {
    if map.is_empty() { Json::Array(Vec::new()) } else { Json::Object(map) }
}

/// What a save would store for `value`: a JSON column keeps its text, anything else is itself.
fn stored_form(kind: Kind, value: &Json) -> Json {
    match kind {
        Kind::Json if !value.is_null() => Json::String(php_json_encode(value)),
        Kind::Date => match value {
            Json::String(date) => Json::String(format!("{date} 00:00:00")),
            other => other.clone(),
        },
        _ => value.clone(),
    }
}

/// Whether a row holds what a save would store (`raw`) next to `mod`: when that is not exactly `mod`, when nothing changed
/// (a full save's untouched column), or when it is not a plain value.
fn needs_stored(old: &Json, new: &Json, stored: &Json) -> bool {
    stored != new || old == new || stored.is_array() || stored.is_object()
}

fn row(build: &Build<'_>, col: &Col) -> Map<String, Json> {
    let keys = &build.config.diff_keys;
    let mut row = Map::new();

    if is_mergeable(build, &col.name, &col.old, &col.new) {
        let (old, new) = (sub_keys(&col.old, true).unwrap_or_default(), sub_keys(&col.new, false).unwrap_or_default());
        let (changed, removed) = merge_keys(&old, &new);

        row.insert(
            keys.original.clone(),
            map_or_empty_list(pick(&old, |key| changed.iter().chain(&removed).any(|k| k == key))),
        );
        row.insert(keys.modified.clone(), map_or_empty_list(pick(&new, |key| changed.iter().any(|k| k == key))));

        // A merge writes only what changed, leaving alone what changed since the request, unless it has to drop a key or
        // only the order changed: only writing the whole value can do those.
        if build.for_approval && (!removed.is_empty() || changed.is_empty()) {
            row.insert(keys.stored.clone(), stored_form(Kind::Json, &col.new));
        }

        return row;
    }

    row.insert(keys.original.clone(), col.old.clone());
    row.insert(keys.modified.clone(), col.new.clone());

    if build.for_approval {
        let stored = stored_form(col.kind, &col.new);

        if needs_stored(&col.old, &col.new, &stored) {
            row.insert(keys.stored.clone(), stored);
        }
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
            let kind = if is_wrapper(value) {
                Kind::Binary
            } else if value.is_array() || value.is_object() {
                Kind::Json
            } else {
                Kind::Plain
            };
            let mut row = Map::new();
            row.insert(keys.original.clone(), Json::Null);
            row.insert(keys.modified.clone(), value.clone());

            let stored = stored_form(kind, value);
            if needs_stored(&Json::Null, value, &stored) {
                row.insert(keys.stored.clone(), stored);
            }

            (name.clone(), Json::Object(row))
        })
        .collect()
}

/// One column a diff writes.
#[derive(Debug, Clone)]
pub(crate) struct Write {
    pub column: String,
    pub value: Json,
    /// What a save would have stored (`raw`), which for a JSON column is its text.
    pub stored: bool,
}

/// Reads a column of the row being changed.
pub(crate) type Current<'a> = &'a dyn Fn(&str) -> Result<Option<Json>>;

/// Whether a column holding the second value still holds the third, which a diff recorded.
pub(crate) type Same<'a> = &'a dyn Fn(&str, &Json, &Json) -> bool;

fn change_of<'a>(column: &str, change: &'a Json) -> Result<&'a Map<String, Json>> {
    change.as_object().ok_or_else(|| Error::InvalidData(format!("The diff row of [{column}] is not an object.")))
}

fn proposed_of<'a>(column: &str, change: &'a Map<String, Json>, config: &Config) -> Result<&'a Json> {
    let key = &config.diff_keys.modified;

    change.get(key).ok_or_else(|| Error::InvalidData(format!("The diff row of [{column}] has no `{key}`.")))
}

/// The first column the diff would write that no longer holds what it held when the request was made, and does not hold
/// what the request proposes either: writing it would undo a change made since.
///
/// `ignore` is the timestamp every write moves. A mergeable column is compared key by key, over the keys the diff touches.
///
/// # Errors
///
/// A malformed diff row, and a column that cannot be read.
pub(crate) fn conflict<'a>(
    diff: &'a Map<String, Json>,
    current: Current<'_>,
    same: Same<'_>,
    ignore: Option<&str>,
    policy: &Policy,
    config: &Config,
) -> Result<Option<&'a str>> {
    let keys = &config.diff_keys;

    for (column, change) in diff {
        if ignore == Some(column.as_str()) {
            continue;
        }

        let change = change_of(column, change)?;
        let original = change.get(&keys.original).unwrap_or(&Json::Null);
        let proposed = proposed_of(column, change, config)?;

        // A column the diff leaves alone.
        if !change.contains_key(&keys.stored) && original == proposed {
            continue;
        }

        // A column the model does not have fails where it is written.
        let Some(existing) = current(column)? else { continue };

        let merged = policy.mergeable.contains(&column.as_str());
        let changed = match (sub_keys(original, false), sub_keys(proposed, false)) {
            (Some(was), Some(will)) if merged => sub_keys(&existing, true).is_none_or(|existing| {
                was.keys().chain(will.keys()).any(|key| {
                    let now = existing.get(key);
                    now != was.get(key) && now != will.get(key)
                })
            }),
            _ => !same(column, &existing, original) && !same(column, &existing, proposed),
        };

        if changed {
            return Ok(Some(column));
        }
    }

    Ok(None)
}

/// The whole value a mergeable column would get, when the keys set since the request make writing the recorded one wrong:
/// the current value without the keys the request dropped, with the ones it changed.
fn merged_since(change: &Map<String, Json>, existing: &Json, config: &Config) -> Option<Json> {
    let keys = &config.diff_keys;
    let was = sub_keys(change.get(&keys.original)?, false)?;
    let will = sub_keys(change.get(&keys.modified)?, false)?;
    let mut merged = sub_keys(existing, true)?;
    let recorded = match change.get(&keys.stored)? {
        Json::String(text) => serde_json::from_str::<Json>(text).ok()?,
        other => other.clone(),
    };
    merged.retain(|key, _| !was.contains_key(key) || will.contains_key(key));
    merged.extend(will);

    (sub_keys(&recorded, true)? != merged).then(|| Json::Object(merged))
}

/// The values a diff writes into an existing row, which `current` reads. Applies a legacy-shaped diff, touching only the
/// columns present in it.
///
/// # Errors
///
/// A row of the diff that is not an object, and a column that cannot be read to merge into it.
pub(crate) fn writes(
    diff: &Map<String, Json>,
    current: Current<'_>,
    policy: &Policy,
    config: &Config,
) -> Result<Vec<Write>> {
    let keys = &config.diff_keys;
    let mut writes = Vec::new();

    for (column, change) in diff {
        let change = change_of(column, change)?;
        let mergeable = policy.mergeable.contains(&column.as_str());

        if let Some(stored) = change.get(&keys.stored) {
            // Written whole, a mergeable column would lose the keys set since the request.
            let merged = if mergeable && !policy.overwrite_conflicts {
                current(column)?.and_then(|existing| merged_since(change, &existing, config))
            } else {
                None
            };
            writes.push(match merged {
                Some(value) => Write { column: column.clone(), value, stored: false },
                None => Write { column: column.clone(), value: stored.clone(), stored: true },
            });
            continue;
        }

        let original = change.get(&keys.original).unwrap_or(&Json::Null);
        let proposed = proposed_of(column, change, config)?;

        // Unchanged on both sides, as every untouched column of a full save: writing it back would undo whatever
        // changed the column since the request was made.
        if original == proposed {
            continue;
        }

        let value = match (current(column)?, proposed) {
            // The diff holds the top-level keys that changed, so a key is a name, dots and all, never a path.
            (Some(Json::Object(mut merged)), Json::Object(changed)) if mergeable => {
                merged.extend(changed.clone());
                Json::Object(merged)
            }
            _ => proposed.clone(),
        };

        writes.push(Write { column: column.clone(), value, stored: false });
    }

    Ok(writes)
}

/// The values a held creation proposes, by column.
///
/// # Errors
///
/// A row of the diff with no proposed value.
pub(crate) fn proposed(diff: &Map<String, Json>, config: &Config) -> Result<Map<String, Json>> {
    diff.iter()
        .map(|(column, change)| Ok((column.clone(), proposed_of(column, change_of(column, change)?, config)?.clone())))
        .collect()
}

/// An item's proposed values in the shape of a whole diff.
pub(crate) fn item_to_diff(
    original: Option<&Json>,
    proposed: Option<&Json>,
    parent: &Json,
    config: &Config,
) -> Result<Map<String, Json>> {
    let keys = &config.diff_keys;
    let mut diff = Map::new();
    let proposed = proposed
        .and_then(Json::as_object)
        .ok_or_else(|| Error::InvalidData("The values of the item are not an object.".into()))?;

    for (column, value) in proposed {
        let mut row = Map::new();
        row.insert(keys.original.clone(), original.and_then(|o| o.get(column)).cloned().unwrap_or(Json::Null));
        row.insert(keys.modified.clone(), value.clone());

        if let Some(stored) = parent.get(column).and_then(|row| row.get(&keys.stored)) {
            row.insert(keys.stored.clone(), stored.clone());
        }

        diff.insert(column.clone(), Json::Object(row));
    }

    Ok(diff)
}
