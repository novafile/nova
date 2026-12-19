//! [facet](https://facet.rs) integration for NOVA: reflection-based
//! (de)serialization to text, binary and values.
//!
//! `#[derive(Facet)]` gives a type a `SHAPE`; this crate reads values through
//! `facet_reflect::Peek` and builds them through `facet_reflect::Partial`, so
//! no per-format code is generated. The mapping and the API mirror the serde
//! binding, `novafile-serde` (spec §11.3).
//!
//! ```
//! use facet::Facet;
//!
//! #[derive(Facet, Debug, PartialEq)]
//! #[repr(u8)]
//! enum Status { Active, Failed(String) }
//!
//! #[derive(Facet, Debug, PartialEq)]
//! struct Service { id: String, port: u16, status: Status }
//!
//! let s = Service { id: "api".into(), port: 3000, status: Status::Failed("oom".into()) };
//! let text = novafile_facet::to_string(&s).unwrap();
//! assert_eq!(text, "id: api\nport: 3000\nstatus: !Failed(oom)\n");
//! assert_eq!(novafile_facet::from_str::<Service>(&text).unwrap(), s);
//! ```
//!
//! # Mapping
//!
//! | Rust (as facet describes it) | NOVA |
//! | --- | --- |
//! | `bool`, `i8`…`i128`, `u8`…`u128`, `isize`/`usize`, `f32`/`f64`, `char`, `String`/`&str`/`Cow<str>` | bool, int, float, string (char), string |
//! | `Vec<u8>`, `[u8; N]`, `&[u8]`, `Box<[u8]>` (anything facet exposes as bytes) | bytes |
//! | `None`, `()`, unit struct | null |
//! | `Some(x)`, newtype struct (`struct S(T)`, transparent or not), `#[facet(transparent)]`, `Box`/`Arc`/`Rc` | `x` |
//! | `Vec<T>`, `VecDeque<T>`, arrays, slices | list |
//! | `HashSet<T>`, `BTreeSet<T>` | set |
//! | tuples, tuple structs | tuple |
//! | struct, map with string keys | record (field order = declaration order) |
//! | map with other keys | map (when deserializing, numeric and boolean keys also accept their string form, as in JSON objects) |
//! | unit / newtype / tuple / struct variant | `!Tag`, `!Tag(x)`, `!Tag((a, b))`, `!Tag({…})` |
//! | `Result<T, E>` | `!Ok(x)`, `!Err(e)` |
//! | [`novafile_value::Timestamp`], `Duration`, `Decimal`, `Rational` | the corresponding kind |
//! | [`novafile_value::Value`] | itself, losslessly |
//! | `std::time::Duration` | duration |
//! | other scalars with `Display`/`FromStr` (e.g. `IpAddr`) | string |
//!
//! The NOVA value types implement `Facet` through `novafile-value`'s `facet`
//! feature, which this crate enables: the four scalar kinds as opaque types
//! with a `String` proxy (so other facet formats write their canonical text),
//! `Value` as an opaque type. This crate recognizes them by shape.
//!
//! # Deserialization
//!
//! The Rust type acts as a schema, as in `novafile-serde`: a string such as
//! `2026-11-17T16:00:00Z` deserializes into a [`novafile_value::Timestamp`]
//! field, a string naming a unit variant into an enum, a JSON-style
//! single-entry record `{Tag: payload}` into an enum, and numeric map keys
//! accept their string form. Errors carry NOVA paths
//! (`services[1].port: invalid value: integer `70000`, expected u16`).
//!
//! # Attributes
//!
//! These `#[facet(...)]` attributes are honored: `rename`, `rename_all`,
//! `alias`, `default` (field and container), `skip`, `skip_serializing`,
//! `skip_deserializing`, `skip_serializing_if`, `skip_unless_truthy`,
//! `transparent`, `deny_unknown_fields`, `flatten` (structs and maps),
//! `proxy` (field and container), `untagged`, `tag` (internally tagged),
//! `tag` + `content` (adjacently tagged), `is_numeric` and `other` (unit
//! catch-all variant).
//!
//! # Differences from `novafile-serde`
//!
//! - facet requires enums to declare a `repr` (`#[repr(u8)]`, `#[repr(C)]`, …).
//! - `Vec<u8>` is bytes (serde, without `serde_bytes`, sees a sequence).
//! - Arrays (`[T; N]`) are lists; serde writes them as tuples. Each crate reads
//!   the other's form, and a derived schema (a tuple) accepts both.
//! - Sets are native, so there is no `with::set` helper; `std::time::Duration`
//!   maps to a duration without a helper.
//! - facet 0.46 has no `Facet` impl for `std::time::SystemTime`, so it has no
//!   mapping; use [`novafile_value::Timestamp`].
//! - Borrowed targets (`&str`, `&[T]`) cannot be deserialized: values are
//!   built from an owned [`novafile_value::Value`]. Use `String`, `Vec<T>` or `Cow`.
//! - facet's dynamic value types (`facet_value::Value`) and metadata
//!   containers are not supported.

mod de;
mod error;
mod ser;

pub use error::Error;
pub use novafile_text::Profile;

use facet::Facet;
use novafile_value::Value;

/// Convert any `Facet` type into a NOVA value.
///
/// # Errors
///
/// Fails if `v` holds something NOVA cannot represent: an unsupported type,
/// a `u128` or `std::time::Duration` beyond NOVA's range, or colliding keys.
pub fn to_value<'a, T: ?Sized + Facet<'a>>(v: &T) -> Result<Value, Error> {
    ser::value(facet_reflect::Peek::new(v))
}

/// Build a `Facet` type from a NOVA value.
///
/// # Errors
///
/// Fails if the value does not fit the shape of `T`: a wrong kind, an
/// out-of-range number, an unknown variant, or a missing field.
pub fn from_value<T: Facet<'static>>(v: Value) -> Result<T, Error> {
    de::build(v)
}

/// Serialize to human text.
///
/// # Errors
///
/// Fails if [`to_value`] does.
pub fn to_string<'a, T: ?Sized + Facet<'a>>(v: &T) -> Result<String, Error> {
    to_string_with(v, Profile::Human)
}

/// Serialize to text in the given profile (human, compact, canonical).
///
/// # Errors
///
/// Fails if [`to_value`] does.
pub fn to_string_with<'a, T: ?Sized + Facet<'a>>(v: &T, profile: Profile) -> Result<String, Error> {
    Ok(novafile_text::to_text(&to_value(v)?, profile))
}

/// Deserialize from a NOVA text data document.
///
/// The Rust type acts as a schema: a string such as `2026-11-17T16:00:00Z`
/// deserializes into a [`novafile_value::Timestamp`] field, a string naming a
/// unit variant into an enum, and so on.
///
/// # Errors
///
/// Fails if `s` is not valid NOVA text or if [`from_value`] fails.
pub fn from_str<T: Facet<'static>>(s: &str) -> Result<T, Error> {
    let v = novafile_text::parse(s).map_err(|e| Error::new(e.with_source(s)))?;
    from_value(v)
}

/// Deserialize after resolving the document against a NOVA schema (spec §6.3).
///
/// If the document has a `@schema` line and `schema` has a name and version,
/// the reference must name the same schema at a version it can read (spec §6.7).
/// Documents without `@schema`, and anonymous schemas, skip that check.
///
/// # Errors
///
/// Fails if `s` is not valid NOVA text, its `@schema` reference does not match
/// `schema`, it does not conform to `schema` (all issues are joined into one
/// message), or if [`from_value`] fails.
pub fn from_str_with_schema<T: Facet<'static>>(s: &str, schema: &novafile_schema::Schema) -> Result<T, Error> {
    from_value(resolved(s, schema, novafile_schema::Schema::resolve)?)
}

/// Deserialize one layer of a layered configuration after resolving it
/// partially against a NOVA schema ([`novafile_schema::Schema::resolve_partial`],
/// proposal 0010).
///
/// Every record field may be absent and record rules are not checked, but
/// types, patterns, ranges and closed records are, and so is the `@schema`
/// reference, as in [`from_str_with_schema`]. Defaults are not filled in, so
/// `T` usually has `Option` fields or `#[serde(default)]`. Check the merged
/// configuration against the schema in full afterwards.
///
/// # Errors
///
/// As [`from_str_with_schema`], with the partial checks.
pub fn from_str_with_schema_partial<T: Facet<'static>>(s: &str, schema: &novafile_schema::Schema) -> Result<T, Error> {
    from_value(resolved(s, schema, novafile_schema::Schema::resolve_partial)?)
}

/// Deserialize a sealed document (proposal 0012): unwrap its data key from its
/// `@seal` lines with the first of `identities` that can, decrypt its sealed values,
/// then resolve against `schema` as [`from_str_with_schema`] does. A document
/// without sealed values needs no identity.
///
/// ```ignore
/// let id = novafile_seal::AgeIdentity::parse(&std::env::var("NOVA_IDENTITY")?)?;
/// let config: Config = from_str_with_schema_unseal(&text, &schema, &[&id])?;
/// ```
///
/// # Errors
///
/// As [`from_str_with_schema`], and if no identity unwraps the key or a sealed
/// value does not decrypt.
#[cfg(feature = "seal")]
pub fn from_str_with_schema_unseal<T: Facet<'static>>(
    s: &str,
    schema: &novafile_schema::Schema,
    identities: &[&dyn novafile_seal::Identity],
) -> Result<T, Error> {
    let sources = novafile_seal::Sources {
        identities,
        ..novafile_seal::Sources::default()
    };
    from_str_with_sources(s, schema, &sources)
}

/// Deserialize a document whose values may be sealed (proposal 0012) or fetched from
/// outside it with `@file` and `@env` (proposal 0013): `sources` names the identities,
/// the secrets directory and whether the environment is read. Nothing else is fetched.
///
/// ```ignore
/// let id = novafile_seal::AgeIdentity::parse(&std::env::var("NOVA_IDENTITY")?)?;
/// let sources = novafile_seal::Sources {
///     identities: &[&id],
///     secrets_dir: Some(std::path::Path::new("/var/run/secrets/app")),
///     environment: true,
/// };
/// let config: Config = from_str_with_sources(&text, &schema, &sources)?;
/// ```
///
/// # Errors
///
/// As [`from_str_with_schema_unseal`], and if a reference cannot be fetched or its
/// text is not a value of the type at its place.
#[cfg(feature = "seal")]
pub fn from_str_with_sources<T: Facet<'static>>(s: &str, schema: &novafile_schema::Schema, sources: &novafile_seal::Sources<'_>) -> Result<T, Error> {
    from_value(resolved_with(s, schema, novafile_schema::Schema::resolve, |doc, v| {
        sources.open(&doc.directives, v, schema).map_err(|e| Error::new(e.to_string()))
    })?)
}

/// Parse `s`, check its `@schema` reference against `schema`, and resolve its
/// value with `resolve`, for [`from_str_with_schema`] and [`from_str_with_schema_partial`].
///
/// # Errors
///
/// Fails if `s` is not valid NOVA text, its `@schema` reference does not match
/// `schema`, or `resolve` reports issues (joined into one message).
fn resolved(s: &str, schema: &novafile_schema::Schema, resolve: ResolveFn) -> Result<novafile_value::Value, Error> {
    resolved_with(s, schema, resolve, |_, v| {
        if v.contains_references() {
            return Err(Error::new(
                "the document has @file or @env references, which this loader does not fetch; load it with from_str_with_sources",
            ));
        }

        Ok(v)
    })
}

/// [`resolved`], with `open` applied to the stored value before resolution: the
/// place where sealed values are decrypted.
///
/// # Errors
///
/// As [`resolved`], and whatever `open` returns.
fn resolved_with(
    s: &str,
    schema: &novafile_schema::Schema,
    resolve: ResolveFn,
    open: impl FnOnce(&novafile_text::Document, novafile_value::Value) -> Result<novafile_value::Value, Error>,
) -> Result<novafile_value::Value, Error> {
    let doc = novafile_text::parse_document(s).map_err(|e| Error::new(e.with_source(s)))?;
    if let Some(r) = doc.directive("schema")
        && schema.reference().is_some()
    {
        schema.accepts_reference(r).map_err(Error::new)?;
    }

    let v = open(&doc, doc.value().map_err(|e| Error::new(e.with_source(s)))?)?;
    resolve(schema, &v).map_err(|issues| Error::new(issues.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")))
}

/// A resolution of a value against a schema: [`novafile_schema::Schema::resolve`] or its partial form.
type ResolveFn = fn(&novafile_schema::Schema, &novafile_value::Value) -> Result<novafile_value::Value, Vec<novafile_schema::Issue>>;

/// Serialize to a binary frame (spec §5.4).
///
/// # Errors
///
/// Fails if [`to_value`] does.
pub fn to_vec<'a, T: ?Sized + Facet<'a>>(v: &T) -> Result<Vec<u8>, Error> {
    let frame = novafile_binary::Frame {
        schema: None,
        value: to_value(v)?,
        meta: false,
        seal: Vec::new(),
    };

    Ok(novafile_binary::encode_frame(&frame, novafile_binary::FrameOptions::default()))
}

/// Deserialize from a binary frame.
///
/// # Errors
///
/// Fails if `b` is not a valid frame, has trailing bytes, or if
/// [`from_value`] fails.
pub fn from_slice<T: Facet<'static>>(b: &[u8]) -> Result<T, Error> {
    let (frame, n) = novafile_binary::decode_frame(b).map_err(|e| Error::new(e.to_string()))?;
    if n != b.len() {
        return Err(Error::new("trailing bytes after frame"));
    }

    from_value(frame.value)
}
