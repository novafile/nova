//! WebAssembly bindings for NOVA, built with [wasm-bindgen](https://rustwasm.github.io/docs/wasm-bindgen/).
//!
//! Documents cross the JavaScript boundary as strings (NOVA text or JSON) or as bytes
//! (binary frames), never as JavaScript values, so no value loses precision. A failed
//! call throws a `NovaError` (see [`Error`]): an `Error` with the kind of failure, the
//! argument it refers to, the position in that argument, and the issues found.
//!
//! The exports mirror the library crates, not the `nvf` command: they do not redact
//! classified values, and schemas import only the bundled standard library.
//!
//! JavaScript gets these bindings as the npm package `@novafile/nova`, which
//! `npm/build.sh` builds, packs and tests.
//!
//! ```js
//! import init, { get } from "@novafile/nova";
//! await init();
//! get("services:\n  - id: api\n    replicas: 5\n", "services[id=api].replicas");
//! ```

mod error;
mod options;
mod seal;

pub use error::{Error, ErrorKind, Issue, is_nova_error};
pub use novafile_seal::Stanza;
pub use options::{EncodeOptions, ToJsonOptions};
#[cfg(feature = "age")]
pub use seal::{age_unwrap, age_wrap, age_wrap_js};
pub use seal::{generate_key, merge, references, resolve_references, seal_with_key, seal_with_key_js, stanzas, stanzas_js, unseal_with_key, validate_partial};

use std::cell::RefCell;

use novafile_binary::{Frame, FrameOptions};
use novafile_text::Profile;
use novafile_value::Value;
use wasm_bindgen::prelude::*;

/// Result type of every export.
type R<T> = Result<T, Error>;

/// Reformats a NOVA text document.
///
/// `profile` is `human` (the default), `compact` or `canonical`. The `human` profile
/// keeps comments, blank lines and spellings. The `compact` profile drops them, and
/// the `canonical` profile uses canonical spellings.
///
/// # Errors
///
/// Returns an error if `profile` is unknown, or if `src` does not parse or is a template.
#[wasm_bindgen]
pub fn format(src: &str, #[wasm_bindgen(unchecked_optional_param_type = "Profile")] profile: Option<String>) -> R<String> {
    let profile = profile_of(profile)?;
    novafile_text::format_preserving(src, profile).map_err(|e| Error::parse("src", &e))
}

/// Converts a NOVA text document to JSON.
///
/// Some NOVA values have no exact JSON form, for example decimals and timestamps.
/// With `strict`, such a value is an error. Without it, the value maps to its
/// nearest JSON form.
///
/// # Errors
///
/// Returns an error if `src` does not parse, or if `strict` is set and the
/// conversion loses information. The error lists each loss as an issue.
pub fn to_json(src: &str, pretty: bool, strict: bool) -> R<String> {
    let (json, warnings) = novafile_json::to_json_string(&parse("src", src)?, pretty);
    if strict && !warnings.is_empty() {
        return Err(Error::lossy(&warnings));
    }

    Ok(json)
}

/// The JavaScript `toJson(src, options?)`: [`to_json`] with an options object.
///
/// # Errors
///
/// Returns the errors of [`to_json`].
#[wasm_bindgen(js_name = toJson)]
#[expect(clippy::needless_pass_by_value, reason = "wasm-bindgen cannot pass an optional imported type by reference")]
pub fn to_json_js(src: &str, options: Option<ToJsonOptions>) -> R<String> {
    check_options(options.as_deref())?;
    let pretty = options.as_ref().and_then(ToJsonOptions::pretty).unwrap_or(false);
    let strict = options.as_ref().and_then(ToJsonOptions::strict).unwrap_or(false);
    to_json(src, pretty, strict)
}

/// Converts a JSON document to NOVA text in the given `profile` (default `human`).
///
/// # Errors
///
/// Returns an error if `profile` is unknown or `json` is not valid JSON.
#[wasm_bindgen(js_name = fromJson)]
pub fn from_json(json: &str, #[wasm_bindgen(unchecked_optional_param_type = "Profile")] profile: Option<String>) -> R<String> {
    let profile = profile_of(profile)?;
    let value = novafile_json::from_json_str(json).map_err(|m| Error::new(ErrorKind::Syntax, "json", m))?;
    Ok(novafile_text::to_text(&value, profile))
}

/// Answers a query such as `services[id=api].{replicas,port}`.
///
/// The answer is NOVA text in the given `profile` (default `human`), with `@revision`
/// and `@scope` directives, ready to use as the base of a patch.
///
/// # Errors
///
/// Returns an error if `profile` is unknown, `src` does not parse, or the query
/// is invalid or matches nothing.
#[wasm_bindgen]
pub fn get(src: &str, query: &str, #[wasm_bindgen(unchecked_optional_param_type = "Profile")] profile: Option<String>) -> R<String> {
    let profile = profile_of(profile)?;
    let response = novafile_patch::get(&parse("src", src)?, query).map_err(|m| Error::new(ErrorKind::Query, "query", m))?;
    Ok(response.to_text(profile))
}

/// Applies a patch atomically to a NOVA text document and keeps its comments and layout.
///
/// With `schema` (schema source text), the patched document must conform to it.
///
/// # Errors
///
/// Returns an error if `src`, the patch or `schema` does not parse, the patch names a
/// schema that `schema` cannot read, its base revision or tests do not match, an
/// operation fails, or the result does not conform to `schema`.
#[wasm_bindgen]
#[expect(clippy::needless_pass_by_value, reason = "wasm-bindgen cannot pass an optional string by reference")]
pub fn patch(src: &str, patch: &str, schema: Option<String>) -> R<String> {
    // Parsed here first, so a syntax error in the document reports `src`, not `patch`.
    parse("src", src)?;
    let patch = novafile_patch::parse_patch(patch).map_err(|e| Error::patch(e, Vec::new()))?;
    let schema = schema
        .as_deref()
        .map(novafile_schema::parse_schema)
        .transpose()
        .map_err(|e| Error::schema(&e))?;
    if let (Some(s), Some(r)) = (&schema, &patch.schema)
        && s.reference().is_some()
    {
        s.accepts_reference(r).map_err(|m| Error::new(ErrorKind::Reference, "patch", m))?;
    }

    // The patch library takes issues as strings; keep the structured ones for the error.
    let found = RefCell::new(Vec::new());
    let validate = |v: &Value| match &schema {
        Some(s) => s.validate(v).map_err(|issues| {
            let messages = issues.iter().map(ToString::to_string).collect();
            *found.borrow_mut() = Error::invalid("src", &issues).issues;
            messages
        }),
        None => Ok(()),
    };

    let edit = novafile_patch::apply_to_source(src, &patch, &validate);
    edit.map(|e| e.text).map_err(|e| Error::patch(e, found.take()))
}

/// Returns a conditional patch that turns document `a` into document `b`.
///
/// # Errors
///
/// Returns an error if `a` or `b` does not parse.
#[wasm_bindgen]
pub fn diff(a: &str, b: &str) -> R<String> {
    Ok(novafile_patch::diff(&parse("a", a)?, &parse("b", b)?).to_string())
}

/// Validates a document against a schema and returns the resolved document.
///
/// The resolved document has defaults filled in and is written in the given
/// `profile` (default `human`).
///
/// # Errors
///
/// Returns an error if `profile` is unknown, `src` or `schema` does not parse, the
/// document names a schema that `schema` cannot read, or the document does not
/// conform. The error lists each problem as an issue.
#[wasm_bindgen]
pub fn validate(src: &str, schema: &str, #[wasm_bindgen(unchecked_optional_param_type = "Profile")] profile: Option<String>) -> R<String> {
    let profile = profile_of(profile)?;
    let schema = novafile_schema::parse_schema(schema).map_err(|e| Error::schema(&e))?;
    let doc = novafile_text::parse_document(src).map_err(|e| Error::parse("src", &e))?;
    if let Some(r) = doc.directive("schema")
        && schema.reference().is_some()
    {
        schema.accepts_reference(r).map_err(|m| Error::new(ErrorKind::Reference, "src", m))?;
    }

    let value = doc.value().map_err(|e| Error::parse("src", &e))?;
    let resolved = schema.resolve(&value).map_err(|issues| Error::invalid("src", &issues))?;
    Ok(novafile_text::to_text(&resolved, profile))
}

/// Returns the revision of a document: the SHA-256 of its canonical encoding.
///
/// # Errors
///
/// Returns an error if `src` does not parse.
#[wasm_bindgen]
pub fn revision(src: &str) -> R<String> {
    Ok(novafile_value::revision(&parse("src", src)?).to_string())
}

/// Encodes a NOVA text document as one binary frame.
///
/// The frame keeps the document's `@schema` reference. A `canonical` frame is
/// deterministic: it has no string dedupe and no record tables.
///
/// # Errors
///
/// Returns an error if `src` does not parse.
pub fn encode(src: &str, canonical: bool) -> R<Vec<u8>> {
    let doc = novafile_text::parse_document(src).map_err(|e| Error::parse("src", &e))?;
    let frame = Frame {
        schema: doc.directive("schema").map(str::to_owned),
        value: doc.value().map_err(|e| Error::parse("src", &e))?,
        meta: false,
        seal: Vec::new(),
    };
    let opts = FrameOptions {
        canonical,
        dedupe_strings: !canonical,
        tables: !canonical,
        checksum: true,
    };

    Ok(novafile_binary::encode_frame(&frame, opts))
}

/// The JavaScript `encode(src, options?)`: [`encode`] with an options object.
///
/// # Errors
///
/// Returns the errors of [`encode`].
#[wasm_bindgen(js_name = encode)]
#[expect(clippy::needless_pass_by_value, reason = "wasm-bindgen cannot pass an optional imported type by reference")]
pub fn encode_js(src: &str, options: Option<EncodeOptions>) -> R<Vec<u8>> {
    check_options(options.as_deref())?;
    encode(src, options.as_ref().and_then(EncodeOptions::canonical).unwrap_or(false))
}

/// Decodes one binary frame to NOVA text in the given `profile` (default `human`).
///
/// # Errors
///
/// Returns an error if `profile` is unknown, `bytes` is not a valid frame, or bytes
/// follow the frame (as in a record stream).
#[wasm_bindgen]
pub fn decode(bytes: &[u8], #[wasm_bindgen(unchecked_optional_param_type = "Profile")] profile: Option<String>) -> R<String> {
    let profile = profile_of(profile)?;
    let (frame, len) = novafile_binary::decode_frame(bytes).map_err(|e| Error::new(ErrorKind::Frame, "bytes", e.to_string()))?;
    if len != bytes.len() {
        return Err(Error::new(ErrorKind::Frame, "bytes", "trailing bytes after the first frame"));
    }

    let directives: Vec<(&str, &str)> = frame.schema.iter().map(|s| ("schema", s.as_str())).collect();
    Ok(novafile_text::document_to_text(&directives, &frame.value, profile))
}

/// Rejects an options argument that is not an object.
///
/// Version 0.8.2 took booleans here, and a getter on `true` reads `undefined`, so an
/// old call such as `toJson(src, false, true)` would silently drop `strict`.
fn check_options(options: Option<&JsValue>) -> R<()> {
    match options {
        Some(o) if !o.is_object() => Err(Error::new(
            ErrorKind::Argument,
            "options",
            "options must be an object such as { strict: true }, not a boolean",
        )),
        _ => Ok(()),
    }
}

/// Parses the NOVA text `src` of the argument `input` into its value.
fn parse(input: &'static str, src: &str) -> R<Value> {
    novafile_text::parse(src).map_err(|e| Error::parse(input, &e))
}

/// Maps a profile name from JavaScript to a [`Profile`]; no name means [`Profile::Human`].
fn profile_of(name: Option<String>) -> R<Profile> {
    name.map_or(Ok(Profile::Human), |name| match name.as_str() {
        "human" => Ok(Profile::Human),
        "compact" => Ok(Profile::Compact),
        "canonical" => Ok(Profile::Canonical),
        other => Err(Error::new(
            ErrorKind::Argument,
            "profile",
            format!("unknown profile {other:?}: use human, compact or canonical"),
        )),
    })
}
