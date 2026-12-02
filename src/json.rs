//! Column values as the JSON the diff keeps, and back.
//!
//! A laravel-rust model has typed fields, so a diff cannot hold PHP's attribute values. Each column is written as the
//! JSON a PHP save would have stored (dates as `Y-m-d H:i:s`, decimals as exact text, bytes that are not UTF-8 as
//! `{"__base64": ".."}`), and read back into the type the column already has: the current value of the row is the template.

use std::borrow::Cow;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use laravel::db::Value;
use laravel::time::{Timestamp, civil, tz::TimeZone};
use md5::{Digest, Md5};
use serde_json::{Map, Number, Value as Json};

use crate::{Error, Result};

/// The key holding bytes that are not valid UTF-8.
pub(crate) const BINARY_KEY: &str = "__base64";

pub(crate) fn binary(bytes: &[u8]) -> Json {
    match std::str::from_utf8(bytes) {
        Ok(text) => Json::String(text.to_owned()),
        Err(_) => {
            let mut wrapper = Map::new();
            wrapper.insert(BINARY_KEY.into(), Json::String(STANDARD.encode(bytes)));
            Json::Object(wrapper)
        }
    }
}

fn is_binary_wrapper(json: &Json) -> Option<&str> {
    let object = json.as_object()?;
    (object.len() == 1).then(|| object.get(BINARY_KEY)?.as_str()).flatten()
}

fn number(value: f64, what: &str) -> Result<Json> {
    Number::from_f64(value).map(Json::Number).ok_or_else(|| {
        Error::Unrepresentable(format!("A non-finite number [{what}] cannot be stored in the JSON diff."))
    })
}

fn civil_datetime(timestamp: Timestamp) -> civil::DateTime {
    timestamp.to_zoned_datetime(TimeZone::UTC).datetime()
}

/// The JSON a column value is kept as. SQL NULL is JSON null.
pub(crate) fn value_to_json(value: &Value<'_>) -> Result<Json> {
    macro_rules! optional {
        ($value:expr, $map:expr) => {
            match $value {
                None => Json::Null,
                Some(inner) => $map(inner),
            }
        };
    }

    Ok(match value {
        Value::Boolean(v) => optional!(v, |v: &bool| Json::Bool(*v)),
        Value::SmallInteger(v) => optional!(v, |v: &i16| Json::from(*v)),
        Value::Integer(v) => optional!(v, |v: &i32| Json::from(*v)),
        Value::BigInteger(v) => optional!(v, |v: &i64| Json::from(*v)),
        Value::UnsignedInteger(v) => optional!(v, |v: &u64| Json::from(*v)),
        Value::Real(v) => match v {
            None => Json::Null,
            Some(v) => number(v.to_string().parse::<f64>().unwrap_or(f64::from(*v)), "float")?,
        },
        Value::Double(v) => match v {
            None => Json::Null,
            Some(v) => number(*v, "float")?,
        },
        Value::Text(v) => optional!(v, |v: &Cow<'_, str>| Json::String(v.to_string())),
        Value::Binary(v) => optional!(v, |v: &Cow<'_, [u8]>| binary(v)),
        Value::Date(v) => optional!(v, |v: &civil::Date| Json::String(v.to_string())),
        Value::Time(v) => optional!(v, |v: &civil::Time| Json::String(v.to_string())),
        Value::DateTime(v) => optional!(v, |v: &civil::DateTime| Json::String(v.to_string().replacen('T', " ", 1))),
        Value::Timestamp(v) => {
            optional!(v, |v: &Timestamp| Json::String(civil_datetime(*v).to_string().replacen('T', " ", 1)))
        }
        Value::Decimal(v) => optional!(v, |v: &Cow<'_, laravel::numeric::Decimal>| Json::String(v.to_string())),
        Value::Json(None) => Json::Null,
        Value::Json(Some(encoded)) => {
            serde_json::to_value(encoded).map_err(|e| Error::Unrepresentable(e.to_string()))?
        }
        Value::Uuid(v) => optional!(v, |v: &laravel::str::Uuid| Json::String(v.to_string())),
        Value::Ulid(v) => optional!(v, |v: &laravel::str::Ulid| Json::String(v.to_string())),
        Value::Vector(v) => match v {
            None => Json::Null,
            Some(items) => {
                Json::Array(items.iter().map(|item| number(f64::from(*item), "vector")).collect::<Result<_>>()?)
            }
        },
        _ => return Err(Error::Unrepresentable("This column type cannot be kept in the JSON diff.".into())),
    })
}

fn bad(kind: &str, json: &Json) -> Error {
    Error::Unrepresentable(format!("The value {json} is not a valid {kind} for its column."))
}

fn text_of(json: &Json) -> Option<String> {
    match json {
        Json::String(text) => Some(text.clone()),
        Json::Number(number) => Some(number.to_string()),
        Json::Bool(flag) => Some(if *flag { "1".into() } else { "0".into() }),
        _ => None,
    }
}

fn parse_timestamp(text: &str) -> Option<Timestamp> {
    if let Ok(timestamp) = text.parse::<Timestamp>() {
        return Some(timestamp);
    }
    let datetime: civil::DateTime = text.parse().ok()?;
    datetime.to_zoned_datetime(TimeZone::UTC).ok().map(|zoned| zoned.timestamp())
}

/// The value `json` stands for, of the same type as `template` (a value the column already holds, which keeps its type
/// even when it is NULL).
pub(crate) fn json_to_value(template: &Value<'_>, json: &Json) -> Result<Value<'static>> {
    if json.is_null() {
        return Ok(null_like(template));
    }

    let text = || text_of(json);

    Ok(match template {
        Value::Boolean(_) => Value::Boolean(Some(match json {
            Json::Bool(flag) => *flag,
            Json::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
            Json::String(text) => match text.as_str() {
                "1" | "true" => true,
                "0" | "false" | "" => false,
                _ => return Err(bad("boolean", json)),
            },
            _ => return Err(bad("boolean", json)),
        })),
        Value::SmallInteger(_) => {
            Value::SmallInteger(Some(integer(json)?.try_into().map_err(|_| bad("integer", json))?))
        }
        Value::Integer(_) => Value::Integer(Some(integer(json)?.try_into().map_err(|_| bad("integer", json))?)),
        Value::BigInteger(_) => Value::BigInteger(Some(integer(json)?)),
        Value::UnsignedInteger(_) => Value::UnsignedInteger(Some(
            json.as_u64().or_else(|| text().and_then(|t| t.parse().ok())).ok_or_else(|| bad("integer", json))?,
        )),
        Value::Real(_) => Value::Real(Some(float(json)? as f32)),
        Value::Double(_) => Value::Double(Some(float(json)?)),
        Value::Text(_) => Value::Text(Some(Cow::Owned(match json {
            Json::String(text) => text.clone(),
            Json::Number(_) | Json::Bool(_) => text().unwrap_or_default(),
            other => other.to_string(),
        }))),
        Value::Binary(_) => Value::Binary(Some(Cow::Owned(match is_binary_wrapper(json) {
            Some(encoded) => STANDARD.decode(encoded).map_err(|_| bad("binary", json))?,
            None => text().ok_or_else(|| bad("binary", json))?.into_bytes(),
        }))),
        // PHP keeps a date with the time of the day: `2025-06-07 00:00:00`.
        Value::Date(_) => Value::Date(Some(
            text().and_then(|t| t.get(..10).unwrap_or(&t).parse().ok()).ok_or_else(|| bad("date", json))?,
        )),
        Value::Time(_) => Value::Time(Some(text().and_then(|t| t.parse().ok()).ok_or_else(|| bad("time", json))?)),
        Value::DateTime(_) => {
            Value::DateTime(Some(text().and_then(|t| t.parse().ok()).ok_or_else(|| bad("datetime", json))?))
        }
        Value::Timestamp(_) => {
            Value::Timestamp(Some(text().and_then(|t| parse_timestamp(&t)).ok_or_else(|| bad("timestamp", json))?))
        }
        Value::Decimal(_) => {
            Value::Decimal(Some(Cow::Owned(text().and_then(|t| t.parse().ok()).ok_or_else(|| bad("decimal", json))?)))
        }
        Value::Json(_) => Value::json(json),
        Value::Uuid(_) => Value::Uuid(Some(text().and_then(|t| t.parse().ok()).ok_or_else(|| bad("uuid", json))?)),
        Value::Ulid(_) => Value::Ulid(Some(text().and_then(|t| t.parse().ok()).ok_or_else(|| bad("ulid", json))?)),
        Value::Vector(_) => Value::Vector(Some(Cow::Owned(
            json.as_array()
                .ok_or_else(|| bad("vector", json))?
                .iter()
                .map(|item| item.as_f64().map(|n| n as f32).ok_or_else(|| bad("vector", json)))
                .collect::<Result<_>>()?,
        ))),
        _ => return Err(Error::Unrepresentable("This column type cannot be written from the JSON diff.".into())),
    })
}

fn integer(json: &Json) -> Result<i64> {
    json.as_i64()
        // `as` saturates: a number outside `i64` is refused, not clamped. The upper bound is 2^63, which `i64` cannot hold.
        .or_else(|| {
            json.as_f64()
                .filter(|n| n.fract() == 0.0 && *n >= i64::MIN as f64 && *n < -(i64::MIN as f64))
                .map(|n| n as i64)
        })
        .or_else(|| json.as_str().and_then(|t| t.parse().ok()))
        .or_else(|| json.as_bool().map(i64::from))
        .ok_or_else(|| bad("integer", json))
}

fn float(json: &Json) -> Result<f64> {
    json.as_f64().or_else(|| json.as_str().and_then(|t| t.parse().ok())).ok_or_else(|| bad("number", json))
}

/// A NULL of the type of `template`.
pub(crate) fn null_like(template: &Value<'_>) -> Value<'static> {
    match template {
        Value::Boolean(_) => Value::Boolean(None),
        Value::SmallInteger(_) => Value::SmallInteger(None),
        Value::Integer(_) => Value::Integer(None),
        Value::BigInteger(_) => Value::BigInteger(None),
        Value::UnsignedInteger(_) => Value::UnsignedInteger(None),
        Value::Real(_) => Value::Real(None),
        Value::Double(_) => Value::Double(None),
        Value::Binary(_) => Value::Binary(None),
        Value::Date(_) => Value::Date(None),
        Value::Time(_) => Value::Time(None),
        Value::DateTime(_) => Value::DateTime(None),
        Value::Timestamp(_) => Value::Timestamp(None),
        Value::Decimal(_) => Value::Decimal(None),
        Value::Json(_) => Value::Json(None),
        Value::Uuid(_) => Value::Uuid(None),
        Value::Ulid(_) => Value::Ulid(None),
        Value::Vector(_) => Value::Vector(None),
        _ => Value::Text(None),
    }
}

/// The number of decimals a column type declares: 2 for `decimal(10,2)` and `numeric(10,2)`. `None` when it declares
/// none, as on SQLite.
pub(crate) fn declared_scale(type_name: &str) -> Option<usize> {
    let name = type_name.to_ascii_lowercase();
    if !name.starts_with("decimal(") && !name.starts_with("numeric(") {
        return None;
    }
    let (_, arguments) = name.split_once('(')?;
    let (arguments, _) = arguments.split_once(')')?;
    arguments.split_once(',')?.1.trim().parse().ok()
}

/// A decimal written with the decimals of its column, as MySQL and PHP return it: drivers differ (PostgreSQL gives
/// `10.5000` for a `numeric(10,2)`). Digits that are not zero are never dropped.
pub(crate) fn with_scale(text: &str, scale: usize) -> String {
    let (integer, fraction) = text.split_once('.').unwrap_or((text, ""));
    let mut fraction = fraction.trim_end_matches('0').to_owned();
    while fraction.len() < scale {
        fraction.push('0');
    }

    if fraction.is_empty() { integer.to_owned() } else { format!("{integer}.{fraction}") }
}

/// A number as PHP's `json_encode` writes it: a float with no fraction has no `.0`, and an exponent is used from 1e17
/// up and below 1e-4, as `1.0e+25`.
fn write_number(number: &Number, out: &mut String) {
    let Some(float) = number.as_f64().filter(|_| number.is_f64()) else {
        out.push_str(&number.to_string());
        return;
    };

    if float == 0.0 || (1e-4..1e17).contains(&float.abs()) {
        out.push_str(&float.to_string());
        return;
    }

    let text = format!("{float:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    out.push_str(mantissa);
    if !mantissa.contains('.') {
        out.push_str(".0");
    }
    out.push('e');
    if !exponent.starts_with('-') {
        out.push('+');
    }
    out.push_str(exponent);
}

/// `json_encode` as PHP writes it, so a diff hashes to the same `md5` as the PHP package's: `/` escaped, non-ASCII as
/// `\uXXXX`, an empty object as `[]`.
pub(crate) fn php_json_encode(json: &Json) -> String {
    let mut out = String::new();
    write_json(json, &mut out);
    out
}

fn write_json(json: &Json, out: &mut String) {
    match json {
        Json::Null => out.push_str("null"),
        Json::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Json::Number(number) => write_number(number, out),
        Json::String(text) => write_string(text, out),
        Json::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        // PHP has one empty array: it is `[]` wherever it is.
        Json::Object(map) if map.is_empty() => out.push_str("[]"),
        Json::Object(map) => {
            out.push('{');
            for (index, (key, value)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_json(value, out);
            }
            out.push('}');
        }
    }
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 || (ch as u32) > 0x7f => {
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// `md5(json_encode($diff))`.
pub(crate) fn diff_md5(diff: &Json) -> String {
    hex::encode(Md5::digest(php_json_encode(diff).as_bytes()))
}

/// The bytes of a value that may hold a binary wrapper, for `raw` rows.
pub(crate) fn is_wrapper(json: &Json) -> bool {
    is_binary_wrapper(json).is_some()
}

/// The value a stored (`raw`) diff entry stands for. For a JSON column that is the column's own text, as PHP keeps it:
/// parse it back. Anything else is read as an ordinary value.
pub(crate) fn stored_to_value(template: &Value<'_>, json: &Json) -> Result<Value<'static>> {
    if let (Value::Json(_), Json::String(text)) = (template, json)
        && let Ok(mut parsed) = serde_json::from_str::<Json>(text)
    {
        plain_exponents(&mut parsed);
        return Ok(Value::json(&parsed));
    }

    json_to_value(template, json)
}

/// PHP writes `1.0e+25`, which MySQL reads as `9.999999999999999e24`: the same number written `1e+25` is read exactly,
/// as a save of this crate writes it. A number keeps its text only where serde_json has `arbitrary_precision`.
fn plain_exponents(json: &mut Json) {
    match json {
        Json::Number(number) => {
            let text = number.to_string();
            if text.contains(".0e")
                && let Ok(plain) = text.replacen(".0e", "e", 1).parse()
            {
                *number = plain;
            }
        }
        Json::Array(items) => items.iter_mut().for_each(plain_exponents),
        Json::Object(map) => map.values_mut().for_each(plain_exponents),
        _ => {}
    }
}

/// Whether a column that holds `current` still holds `recorded`, a value a diff kept. `template` is the column's value, for
/// its type: a diff can spell a value another way than the row does, such as a decimal without its trailing zeros.
pub(crate) fn same_value(template: &Value<'_>, current: &Json, recorded: &Json) -> bool {
    if current == recorded {
        return true;
    }

    if matches!(template, Value::Decimal(_)) {
        let plain = |json: &Json| {
            let text = match json {
                Json::String(text) => text.clone(),
                Json::Number(number) => number.to_string(),
                _ => return None,
            };
            Some(if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_owned() } else { text })
        };

        return plain(current).is_some_and(|current| plain(recorded) == Some(current));
    }

    json_to_value(template, recorded).and_then(|value| value_to_json(&value)).is_ok_and(|value| value == *current)
}

/// Bytes as the diff keeps them: text when it is valid UTF-8, `{"__base64": ".."}` otherwise. Pass it as the value of a
/// [`RecordedItem`](crate::RecordedItem) to record bytes that are not text.
#[must_use]
pub fn bytes(value: &[u8]) -> Json {
    binary(value)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn floats_are_written_as_php_writes_them() {
        // `php -r 'echo json_encode($f);'` on PHP 8.5.
        for (float, php) in [
            (10.0, "10"),
            (0.1, "0.1"),
            (-0.0, "-0"),
            (1e15, "1000000000000000"),
            (1e16, "10000000000000000"),
            (1e17, "1.0e+17"),
            (1e25, "1.0e+25"),
            (1e-4, "0.0001"),
            (1e-5, "1.0e-5"),
            (1.5e-7, "1.5e-7"),
            (123_456_789.125, "123456789.125"),
        ] {
            assert_eq!(php_json_encode(&json!(float)), php, "{float}");
        }
        assert_eq!(php_json_encode(&json!([10, u64::MAX])), "[10,18446744073709551615]");
    }

    #[test]
    fn decimals_take_the_scale_of_their_column() {
        assert_eq!(declared_scale("decimal(10,2)"), Some(2));
        assert_eq!(declared_scale("numeric(12, 4)"), Some(4));
        assert_eq!(declared_scale("numeric"), None);
        assert_eq!(declared_scale("varchar(255)"), None);
        assert_eq!(with_scale("10.5000", 2), "10.50");
        assert_eq!(with_scale("10.5", 2), "10.50");
        assert_eq!(with_scale("-3", 2), "-3.00");
        assert_eq!(with_scale("7.000", 0), "7");
        assert_eq!(with_scale("1.2345", 2), "1.2345");
    }

    #[test]
    fn values_a_column_cannot_take_are_refused() {
        let boolean = Value::Boolean(None);
        for text in ["yes", "no", "2"] {
            assert!(json_to_value(&boolean, &json!(text)).is_err(), "{text}");
        }
        for (text, flag) in [("1", true), ("true", true), ("0", false), ("false", false), ("", false)] {
            assert_eq!(json_to_value(&boolean, &json!(text)).unwrap(), Value::Boolean(Some(flag)));
        }

        let integer = Value::BigInteger(None);
        for number in [json!(1e30), json!(-1e30), json!(9.223_372_036_854_776e18), json!(1.5)] {
            assert!(json_to_value(&integer, &number).is_err(), "{number}");
        }
        assert_eq!(json_to_value(&integer, &json!(3.0)).unwrap(), Value::BigInteger(Some(3)));
    }
}
