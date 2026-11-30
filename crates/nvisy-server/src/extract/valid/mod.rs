//! Validation extractor and shared field validators.
//!
//! [`ValidateJson`] deserializes a request body (via the [`Json`] extractor) and
//! then runs `garde::Validate` on it. The [`validators`] module holds custom
//! `garde` validators that DTO fields reference by name, and [`normalize`]
//! holds the serde helpers that normalize a field before it is validated.
//!
//! [`Json`]: crate::extract::Json

pub mod normalize;
mod validated_json;
pub mod validators;

pub use self::validated_json::ValidateJson;
