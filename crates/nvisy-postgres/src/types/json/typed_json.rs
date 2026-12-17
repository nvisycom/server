//! A typed `JSONB` column.
//!
//! [`Json<T>`] maps to Postgres `JSONB` and is parameterized by the value type
//! `T` it holds, so a column reads as `Json<WorkspaceMetadata>` or
//! `Json<NotificationPayload>` rather than a bare `Value`. Writes go through
//! [`encode`](Json::encode); reads pick a policy for what to do with a blob that
//! does not match `T`:
//!
//! - [`strict`](Json::strict) — error on mismatch (callers that treat bad data
//!   as a failure).
//! - [`or_default`](Json::or_default) — repair to `T::default()` on mismatch
//!   (config that must stay usable across shape changes).
//! - [`optional`](Json::optional) — `Some(T)` on a match, `None` on a mismatch
//!   (a response that presents the typed value when it decodes and omits it
//!   otherwise, without failing the row).
//!
//! The value is stored as a [`serde_json::Value`]; `T` is a compile-time marker
//! that fixes what `encode`/reads accept and yield, without the data layer
//! depending on `T`'s internals.

use std::marker::PhantomData;

use diesel::deserialize::{self, FromSql, FromSqlRow};
use diesel::expression::AsExpression;
use diesel::pg::{Pg, PgValue};
use diesel::serialize::{self, Output, ToSql};
use diesel::sql_types::Jsonb;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// A `JSONB` column holding a value of type `T`.
///
/// `Clone`/`Debug`/`PartialEq`/`Eq` are implemented by hand rather than derived,
/// because the derives would wrongly require `T` to implement them — the value
/// type is only a phantom marker (`PhantomData<fn() -> T>`), never stored.
#[derive(AsExpression, FromSqlRow)]
#[diesel(sql_type = Jsonb)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(transparent))]
pub struct Json<T> {
    value: serde_json::Value,
    #[cfg_attr(feature = "schema", schemars(skip))]
    _marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Json<T> {
    fn clone(&self) -> Self {
        Self::from_raw(self.value.clone())
    }
}

impl<T> std::fmt::Debug for Json<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Json").field(&self.value).finish()
    }
}

impl<T> PartialEq for Json<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<T> Eq for Json<T> {}

impl<T> Json<T> {
    /// Wraps a raw JSON value as a column, without checking it against `T`.
    ///
    /// This is how a stored blob enters the type (mirroring `FromSql`); a value
    /// that does not match `T` is caught later by the chosen read policy
    /// (`strict`/`or_default`/`optional`), never here.
    #[must_use]
    pub fn from_raw(value: serde_json::Value) -> Self {
        Self {
            value,
            _marker: PhantomData,
        }
    }

    /// The same stored value, read as a `U`.
    ///
    /// For a column whose value type lives in a crate the data layer does not
    /// depend on: the model holds it as `Json<serde_json::Value>`, and the crate
    /// that owns the type reads it through this.
    #[must_use]
    pub fn cast<U>(self) -> Json<U> {
        Json::from_raw(self.value)
    }

    /// The raw stored value.
    #[must_use]
    pub fn as_value(&self) -> &serde_json::Value {
        &self.value
    }

    /// Whether the stored object is non-empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.value.as_object().is_none_or(serde_json::Map::is_empty)
    }
}

impl<T: Serialize> Json<T> {
    /// Serializes a value into the column.
    ///
    /// # Panics
    ///
    /// Panics if `T` does not serialize to JSON. This is a value-authoring
    /// invariant, not a runtime condition: these value types are plain derived
    /// `Serialize` types whose `to_value` cannot fail, so a panic here means a
    /// value type was defined with a fallible `Serialize` and must be fixed.
    pub fn encode(value: &T) -> Self {
        let value = serde_json::to_value(value).expect("value must serialize to JSON");
        Self::from_raw(value)
    }
}

impl<T: DeserializeOwned> Json<T> {
    /// Decodes the stored value into `T`, erroring on a mismatch.
    ///
    /// # Errors
    ///
    /// A deserialization error if the stored value does not decode into `T`.
    pub fn strict(&self) -> serde_json::Result<T> {
        serde_json::from_value(self.value.clone())
    }

    /// Decodes the stored value into `T`, yielding `None` on a mismatch.
    ///
    /// For a response that presents the typed value when the stored blob decodes
    /// and omits it otherwise — the row is preserved by the surrounding DTO, so a
    /// list can never silently disagree with a count over the same rows.
    #[must_use]
    pub fn optional(&self) -> Option<T> {
        serde_json::from_value(self.value.clone()).ok()
    }
}

impl<T: DeserializeOwned + Default> Json<T> {
    /// Decodes the stored value into `T`, falling back to defaults where it does
    /// not match — for configuration that must stay usable across shape changes
    /// rather than error or surface a raw blob.
    ///
    /// The fallback is per field, at any depth: when the whole object does not
    /// decode, every stored field that still decodes is kept, descending into
    /// nested objects, and only the ones that do not are left to `T`'s defaults.
    /// One stale setting therefore resets only itself, never a sibling. A stored
    /// value that is not an object falls back to `T::default()` whole.
    #[must_use]
    pub fn or_default(&self) -> T {
        if let Ok(value) = serde_json::from_value(self.value.clone()) {
            return value;
        }
        let Value::Object(stored) = &self.value else {
            return T::default();
        };

        let decodes = |object: &Map<String, Value>| {
            serde_json::from_value::<T>(Value::Object(object.clone())).is_ok()
        };
        serde_json::from_value(Value::Object(salvage(stored, &decodes))).unwrap_or_default()
    }
}

/// The fields of `stored` that keep the enclosing value decoding, as judged by
/// `decodes` on a candidate object at this level. A field that does not decode
/// whole but is an object is salvaged field by field in turn, when an empty
/// object in its place still decodes; anything else is left out, to the type's
/// default.
fn salvage(
    stored: &Map<String, Value>,
    decodes: &dyn Fn(&Map<String, Value>) -> bool,
) -> Map<String, Value> {
    let mut kept = Map::new();
    for (key, field) in stored {
        kept.insert(key.clone(), field.clone());
        if decodes(&kept) {
            continue;
        }
        kept.remove(key);

        let Value::Object(inner) = field else {
            continue;
        };
        let siblings = kept.clone();
        let nested = |object: &Map<String, Value>| {
            let mut candidate = siblings.clone();
            candidate.insert(key.clone(), Value::Object(object.clone()));
            decodes(&candidate)
        };
        if nested(&Map::new()) {
            kept.insert(key.clone(), Value::Object(salvage(inner, &nested)));
        }
    }
    kept
}

impl<T> ToSql<Jsonb, Pg> for Json<T> {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Pg>) -> serialize::Result {
        <serde_json::Value as ToSql<Jsonb, Pg>>::to_sql(&self.value, &mut out.reborrow())
    }
}

impl<T> FromSql<Jsonb, Pg> for Json<T> {
    fn from_sql(bytes: PgValue<'_>) -> deserialize::Result<Self> {
        let value = <serde_json::Value as FromSql<Jsonb, Pg>>::from_sql(bytes)?;
        Ok(Self::from_raw(value))
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::Json;

    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Config {
        name: String,
        count: u32,
    }

    #[test]
    fn encode_then_read_round_trips() {
        let config = Config {
            name: "hi".to_owned(),
            count: 3,
        };
        let column = Json::encode(&config);
        assert_eq!(column.strict().unwrap(), config);
        assert_eq!(column.optional(), Some(config));
    }

    #[test]
    fn the_three_read_policies_diverge_on_a_mismatch() {
        // A blob whose shape does not match `Config` (missing `count`, wrong type
        // for `name`).
        let bad = Json::<Config>::from_raw(serde_json::json!({ "name": 123 }));

        // strict surfaces the decode error; optional drops to None; or_default
        // repairs to `Config::default()`.
        assert!(bad.strict().is_err());
        assert_eq!(bad.optional(), None);
        assert_eq!(bad.or_default(), Config::default());
    }

    #[test]
    fn is_empty_is_true_for_an_empty_object_or_a_non_object() {
        assert!(Json::<Config>::from_raw(serde_json::json!({})).is_empty());
        // A non-object blob (the default `'{}'`-shaped column never holds these,
        // but a stray scalar/array counts as "no fields").
        assert!(Json::<Config>::from_raw(serde_json::json!(null)).is_empty());
        assert!(Json::<Config>::from_raw(serde_json::json!([1, 2])).is_empty());
        // A populated object is not empty.
        assert!(!Json::<Config>::from_raw(serde_json::json!({ "name": "x" })).is_empty());
    }
}
