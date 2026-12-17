//! The NOVA semantic value model (spec §2), canonical binary value encoding
//! (spec §5) and revisions (spec §2.13).
//!
//! Every NOVA representation — human text, compact text, binary — maps to
//! exactly this model. Equality, ordering and hashing are all defined in
//! terms of the canonical encoding, which makes them consistent by
//! construction.

mod codec;
mod decimal;
#[cfg(feature = "facet")]
mod facet_support;
mod numeric;
mod rational;
mod record;
#[cfg(feature = "revision")]
mod revision;
#[cfg(feature = "schemars")]
pub mod schemars_support;
#[cfg(feature = "serde")]
pub mod serde_support;
mod time;
mod value_ref;

/// Whether `s` is a valid variant tag: a non-empty string that does not start with `@`
/// (spec §2.11). Tags that are not identifiers, such as `at start` or `=`, are written
/// quoted in text. Tags starting with `@` are reserved for markers that only
/// implementations create, such as [`REDACTED_TAG`], so no input can forge one.
/// Parsers and decoders reject other tags, and bindings refuse to write them.
#[must_use]
pub fn is_variant_tag(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('@')
}

/// `s` as an owned variant tag, or the error parsers, decoders and bindings report
/// when it is not one: the empty tag, or one starting with `@`.
///
/// # Errors
///
/// Returns a message naming the problem if [`is_variant_tag`] rejects `s`.
pub fn variant_tag(s: &str) -> Result<String, String> {
    if is_variant_tag(s) {
        Ok(s.to_owned())
    } else if s.is_empty() {
        Err("variant tag is empty".to_owned())
    } else {
        Err(format!(
            "variant tag {s:?} starts with `@`, which is reserved for implementation markers such as {REDACTED_TAG}"
        ))
    }
}

pub use codec::{
    DecodeError, EncodeOptions, Limits, VarintError, canonical_bytes, decode, decode_prefix, decode_ref, decode_ref_prefix, encode, put_varint, read_varint,
};
pub use decimal::Decimal;
pub use numeric::{f32_to_f64, numeric_cmp};
pub use rational::Rational;
pub use record::{DuplicateKey, Record};
#[cfg(feature = "revision")]
pub use revision::{Revision, revision};
pub use time::{Duration, Timestamp};
pub use value_ref::ValueRef;

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

/// A NOVA value.
///
/// `Set` and `Map` should not contain duplicates (by value equality); use
/// [`Value::set`] / [`Value::map`] to construct them with that check. The
/// canonical encoder sorts records, sets and maps itself, so stored order
/// never influences equality, hashing or canonical bytes.
#[derive(Clone, Debug)]
pub enum Value {
    /// The absence of a value.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A signed integer in the `i128` range.
    Int(i128),
    /// An IEEE 754 binary64 number; all NaNs are equal to each other.
    Float(f64),
    /// An exact decimal number (spec §2.3).
    Decimal(Decimal),
    /// An exact fraction (spec §2.4).
    Rational(Rational),
    /// A UTF-8 string.
    String(String),
    /// An opaque byte string.
    Bytes(Vec<u8>),
    /// A UTC instant (spec §2.6).
    Timestamp(Timestamp),
    /// A signed span of time (spec §2.7).
    Duration(Duration),
    /// An ordered sequence.
    List(Vec<Value>),
    /// A fixed-length sequence whose positions may have different kinds.
    Tuple(Vec<Value>),
    /// An unordered collection of distinct values.
    Set(Vec<Value>),
    /// String-keyed fields (spec §2.10).
    Record(Record),
    /// An unordered association with arbitrary keys, unique by value equality.
    Map(Vec<(Value, Value)>),
    /// A named alternative with an optional payload.
    Variant(String, Option<Box<Value>>),
}

/// The tag of a redaction placeholder (proposal 0009): `@redacted`, or
/// `@redacted("p:…")` with a pseudonym as its string payload. Tags in data cannot
/// start with `@` ([`is_variant_tag`]), so no parsed or decoded document holds this
/// tag. Only redacting readers create it, and writers of stored data must reject it.
pub const REDACTED_TAG: &str = "@redacted";

/// The tag of a sealed value (proposal 0012): `@sealed` with a `bytes` payload that
/// holds a value encrypted under the document's data key. It is the one `@` tag
/// allowed in stored data, and only with a `bytes` payload ([`Value::sealed`]).
pub const SEALED_TAG: &str = "@sealed";

/// The tag of a file reference (proposal 0013): `@file` with a string payload, a
/// relative path under the secrets directory the loader is given.
pub const FILE_TAG: &str = "@file";

/// The tag of an environment reference (proposal 0013): `@env` with a string payload,
/// the name of an environment variable.
pub const ENV_TAG: &str = "@env";

/// A value that a loader fetches from outside the document (proposal 0013).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reference<'a> {
    /// `@file("path")`: the content of a file under the secrets directory.
    File(&'a str),
    /// `@env("NAME")`: the value of an environment variable.
    Env(&'a str),
}

impl Reference<'_> {
    /// Checks the argument: an environment name is `[A-Za-z_][A-Za-z0-9_]*`; a path is
    /// relative, of `[-._A-Za-z0-9]` parts joined by `/`, none of them `.` or `..`.
    ///
    /// # Errors
    ///
    /// Why the argument is not allowed.
    pub fn check(self) -> Result<(), String> {
        match self {
            Reference::Env(n) => {
                let mut chars = n.chars();
                let ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
                if ok {
                    Ok(())
                } else {
                    Err(format!("@env({n:?}): not an environment variable name"))
                }
            }
            Reference::File(p) => {
                // Kubernetes secret keys use these characters; `/` reaches into subdirectories.
                let bad = p.is_empty()
                    || p.len() > 1024
                    || !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '/'))
                    || p.split('/').any(|s| s.is_empty() || s == "." || s == "..");
                if bad {
                    Err(format!(
                        "@file({p:?}): needs a relative path of letters, digits, `-`, `.`, `_` and `/`, without empty, `.` or `..` parts"
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// The reference as written, `@file("…")` or `@env("…")`.
    #[must_use]
    pub fn to_text(self) -> String {
        match self {
            Reference::File(p) => format!("@file({p:?})"),
            Reference::Env(n) => format!("@env({n:?})"),
        }
    }
}

impl Value {
    /// A value fetched from outside the document by `r` (see [`Reference`]).
    #[must_use]
    pub fn reference(r: Reference<'_>) -> Value {
        let (tag, arg) = match r {
            Reference::File(p) => (FILE_TAG, p),
            Reference::Env(n) => (ENV_TAG, n),
        };
        Value::Variant(tag.to_owned(), Some(Box::new(Value::String(arg.to_owned()))))
    }

    /// The reference if this is `@file("…")` or `@env("…")`.
    #[must_use]
    pub fn as_reference(&self) -> Option<Reference<'_>> {
        match self {
            Value::Variant(t, Some(p)) => match (t.as_str(), &**p) {
                (FILE_TAG, Value::String(s)) => Some(Reference::File(s)),
                (ENV_TAG, Value::String(s)) => Some(Reference::Env(s)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether this value or any value inside it is a reference.
    #[must_use]
    pub fn contains_references(&self) -> bool {
        if self.as_reference().is_some() {
            return true;
        }

        match self {
            Value::Variant(_, p) => p.as_ref().is_some_and(|p| p.contains_references()),
            Value::List(l) | Value::Set(l) | Value::Tuple(l) => l.iter().any(Value::contains_references),
            Value::Map(m) => m.iter().any(|(k, v)| k.contains_references() || v.contains_references()),
            Value::Record(r) => r.iter().any(|(_, v)| v.contains_references()),
            _ => false,
        }
    }

    /// A sealed value holding `ciphertext` (see [`SEALED_TAG`]).
    #[must_use]
    pub fn sealed(ciphertext: Vec<u8>) -> Value {
        Value::Variant(SEALED_TAG.to_owned(), Some(Box::new(Value::Bytes(ciphertext))))
    }

    /// The ciphertext if this is a sealed value (see [`SEALED_TAG`]).
    #[must_use]
    pub fn as_sealed(&self) -> Option<&[u8]> {
        match self {
            Value::Variant(t, Some(p)) if t == SEALED_TAG => match &**p {
                Value::Bytes(b) => Some(b),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether this value or any value inside it is sealed.
    #[must_use]
    pub fn contains_sealed(&self) -> bool {
        match self {
            Value::Variant(t, p) => t == SEALED_TAG || p.as_ref().is_some_and(|p| p.contains_sealed()),
            Value::List(l) | Value::Set(l) | Value::Tuple(l) => l.iter().any(Value::contains_sealed),
            Value::Map(m) => m.iter().any(|(k, v)| k.contains_sealed() || v.contains_sealed()),
            Value::Record(r) => r.iter().any(|(_, v)| v.contains_sealed()),
            _ => false,
        }
    }

    /// Whether this is a redaction placeholder (see [`REDACTED_TAG`]).
    #[must_use]
    pub fn is_redacted(&self) -> bool {
        matches!(self, Value::Variant(t, _) if t == REDACTED_TAG)
    }

    /// Whether this value or any value inside it is a redaction placeholder.
    /// The work is linear in the size of the value; the depth is bounded by
    /// the nesting limit of the decoders that build values.
    #[must_use]
    pub fn contains_redacted(&self) -> bool {
        match self {
            Value::Variant(t, p) => t == REDACTED_TAG || p.as_ref().is_some_and(|p| p.contains_redacted()),
            Value::List(l) | Value::Set(l) | Value::Tuple(l) => l.iter().any(Value::contains_redacted),
            Value::Map(m) => m.iter().any(|(k, v)| k.contains_redacted() || v.contains_redacted()),
            Value::Record(r) => r.iter().any(|(_, v)| v.contains_redacted()),
            _ => false,
        }
    }

    /// The lowercase kind name (`"int"`, `"record"`, ...), as used in messages.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Decimal(_) => "decimal",
            Value::Rational(_) => "rational",
            Value::String(_) => "string",
            Value::Bytes(_) => "bytes",
            Value::Timestamp(_) => "timestamp",
            Value::Duration(_) => "duration",
            Value::List(_) => "list",
            Value::Tuple(_) => "tuple",
            Value::Set(_) => "set",
            Value::Record(_) => "record",
            Value::Map(_) => "map",
            Value::Variant(..) => "variant",
        }
    }

    /// Whether this is a list, tuple, set, record or map, or a variant whose
    /// payload is one.
    #[must_use]
    pub fn is_container(&self) -> bool {
        matches!(self, Value::List(_) | Value::Tuple(_) | Value::Set(_) | Value::Record(_) | Value::Map(_))
            || matches!(self, Value::Variant(_, Some(p)) if p.is_container())
    }

    /// Build a set, rejecting duplicate elements.
    ///
    /// # Errors
    ///
    /// Returns an error if two elements are equal.
    pub fn set(items: Vec<Value>) -> Result<Value, String> {
        let mut seen = std::collections::HashSet::new();
        for it in &items {
            if !seen.insert(canonical_bytes(it)) {
                return Err("duplicate set element".into());
            }
        }

        Ok(Value::Set(items))
    }

    /// Build a map, rejecting duplicate keys.
    ///
    /// # Errors
    ///
    /// Returns an error if two keys are equal.
    pub fn map(entries: Vec<(Value, Value)>) -> Result<Value, String> {
        let mut seen = std::collections::HashSet::new();
        for (k, _) in &entries {
            if !seen.insert(canonical_bytes(k)) {
                return Err("duplicate map key".into());
            }
        }

        Ok(Value::Map(entries))
    }

    /// Build a record when every key is a string, else a map.
    ///
    /// This is how the serde, facet and CBOR bindings read a key-value
    /// collection, so they all agree on the result.
    ///
    /// # Errors
    ///
    /// Returns an error if two keys are equal.
    pub fn record_or_map(entries: Vec<(Value, Value)>) -> Result<Value, String> {
        if !entries.iter().all(|(k, _)| matches!(k, Value::String(_))) {
            return Value::map(entries);
        }

        let mut r = Record::new();
        for (k, v) in entries {
            let Value::String(k) = k else {
                unreachable!("all keys are strings: checked above")
            };
            r.insert(k, v).map_err(|e| e.to_string())?;
        }

        Ok(Value::Record(r))
    }

    /// The record, if this is a record.
    #[must_use]
    pub fn as_record(&self) -> Option<&Record> {
        match self {
            Value::Record(r) => Some(r),
            _ => None,
        }
    }

    /// The record, mutably, if this is a record.
    pub fn as_record_mut(&mut self) -> Option<&mut Record> {
        match self {
            Value::Record(r) => Some(r),
            _ => None,
        }
    }

    /// The string, if this is a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// The elements, if this is a list (not a tuple or set).
    #[must_use]
    pub fn as_list(&self) -> Option<&Vec<Value>> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }

    /// Recursively sort record keys (presentation order) by UTF-8 bytes.
    pub fn sort_keys(&mut self) {
        match self {
            Value::Record(r) => {
                r.sort_keys();
                r.iter_mut().for_each(|(_, v)| v.sort_keys());
            }
            Value::List(l) | Value::Tuple(l) | Value::Set(l) => l.iter_mut().for_each(Value::sort_keys),
            Value::Map(m) => m.iter_mut().for_each(|(k, v)| {
                k.sort_keys();
                v.sort_keys();
            }),
            Value::Variant(_, Some(p)) => p.sort_keys(),
            _ => {}
        }
    }

    /// Deep-merge `upper` into `self`, as one configuration layer over the one below
    /// (spec §6.4, partial validation).
    ///
    /// Records merge field by field and maps entry by entry (keys matched by value
    /// equality, §2.12), recursively. Everything else replaces: lists, sets, tuples,
    /// variants, scalars, a value of another kind, and `null`, which overrides and
    /// never deletes. Applications that need other precedence (appending lists,
    /// `null` as deletion) write their own merge.
    ///
    /// Merging is not associative, since a replaced value takes its whole subtree along:
    /// `{db: {url: …}}`, then `{db: null}`, then `{db: {pool: 5}}` gives `{db: {pool: 5}}`, but
    /// merging the last two first gives back `url`. Merge the layers in order, lowest first.
    pub fn merge(&mut self, upper: Value) {
        match (self, upper) {
            (Value::Record(lower), Value::Record(upper)) => {
                for (k, v) in upper.into_entries() {
                    match lower.get_mut(&k) {
                        Some(slot) => slot.merge(v),
                        None => {
                            lower.set(k, v);
                        }
                    }
                }
            }
            (Value::Map(lower), Value::Map(upper)) => {
                for (k, v) in upper {
                    match lower.iter_mut().find(|(lk, _)| *lk == k) {
                        Some((_, slot)) => slot.merge(v),
                        None => lower.push((k, v)),
                    }
                }
            }
            (slot, upper) => *slot = upper,
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_owned())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}

impl From<i64> for Value {
    fn from(i: i64) -> Self {
        Value::Int(i128::from(i))
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<Record> for Value {
    fn from(r: Record) -> Self {
        Value::Record(r)
    }
}

/// Semantic equality (spec §2.12): equal iff canonical encodings are equal.
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        // Fast paths for common scalars, consistent with canonical encoding.
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            _ if self.kind() != other.kind() => false,
            _ => canonical_bytes(self) == canonical_bytes(other),
        }
    }
}

impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        canonical_bytes(self).hash(state);
    }
}

/// The canonical total order (spec §2.12): bytewise order of canonical encodings.
impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        canonical_bytes(self).cmp(&canonical_bytes(other))
    }
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record from `(key, value)` pairs.
    fn rec(entries: Vec<(&str, Value)>) -> Value {
        Value::Record(Record::from_entries(entries.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()).unwrap())
    }

    #[test]
    fn merge_records_deeply_and_replaces_the_rest() {
        let mut base = rec(vec![
            ("name", "app".into()),
            ("db", rec(vec![("host", "localhost".into()), ("port", 5432.into())])),
            ("tags", Value::List(vec!["a".into(), "b".into()])),
            ("debug", Value::Bool(true)),
            ("extra", rec(vec![("x", 1.into())])),
        ]);
        base.merge(rec(vec![
            ("db", rec(vec![("port", 6432.into()), ("user", "ada".into())])),
            ("tags", Value::List(vec!["c".into()])),
            ("debug", Value::Null),
            ("extra", "flat".into()),
            ("new", 1.into()),
        ]));
        assert_eq!(
            base,
            rec(vec![
                ("name", "app".into()),
                ("db", rec(vec![("host", "localhost".into()), ("port", 6432.into()), ("user", "ada".into())])),
                ("tags", Value::List(vec!["c".into()])),
                ("debug", Value::Null),
                ("extra", "flat".into()),
                ("new", 1.into()),
            ])
        );
    }

    #[test]
    fn merge_maps_by_key_equality() {
        let mut base = Value::Map(vec![(1.into(), rec(vec![("a", 1.into())])), (2.into(), "two".into())]);
        base.merge(Value::Map(vec![(1.into(), rec(vec![("b", 2.into())])), (3.into(), "three".into())]));
        assert_eq!(
            base,
            Value::Map(vec![
                (1.into(), rec(vec![("a", 1.into()), ("b", 2.into())])),
                (2.into(), "two".into()),
                (3.into(), "three".into()),
            ])
        );
    }
}
