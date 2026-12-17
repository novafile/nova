//! WebAssembly bindings for NOVA, built with [wasm-bindgen](https://rustwasm.github.io/docs/wasm-bindgen/).
//!
//! Documents cross the JavaScript boundary as strings (NOVA text or JSON) or as bytes
//! (binary frames), never as JavaScript values, so no value loses precision. A failed call throws an `Error` whose
//! message is the Rust error text.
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
//! get("services:\n  - id: api\n    replicas: 5\n", "services[id=api].replicas", "human");
//! ```

use novafile_binary::{Frame, FrameOptions};
use novafile_text::Profile;
use novafile_value::Value;
use wasm_bindgen::prelude::*;

/// Error of an export. JavaScript receives it as a thrown `Error` with this message.
#[derive(Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl From<Error> for JsValue {
    fn from(e: Error) -> Self {
        JsError::new(&e.0).into()
    }
}

impl<T: ToString> From<T> for Error {
    fn from(e: T) -> Self {
        Self(e.to_string())
    }
}

/// Result type of every export.
type R<T> = Result<T, Error>;

/// Reformats a NOVA text document.
///
/// `profile` is `human`, `compact` or `canonical`. The `human` profile keeps comments,
/// blank lines and spellings. The `compact` profile drops them, and the `canonical`
/// profile uses canonical spellings.
///
/// # Errors
///
/// Returns an error if `profile` is unknown, or if `src` does not parse or is a template.
#[wasm_bindgen]
pub fn format(src: &str, profile: &str) -> R<String> {
    Ok(novafile_text::format_preserving(src, profile_of(profile)?)?)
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
/// conversion loses information. The message lists each loss.
#[wasm_bindgen(js_name = toJson)]
pub fn to_json(src: &str, pretty: bool, strict: bool) -> R<String> {
    let (json, warnings) = novafile_json::to_json_string(&novafile_text::parse(src)?, pretty);
    if strict && !warnings.is_empty() {
        return Err(Error(join(&warnings)));
    }

    Ok(json)
}

/// Converts a JSON document to NOVA text in the given `profile`.
///
/// # Errors
///
/// Returns an error if `profile` is unknown or `json` is not valid JSON.
#[wasm_bindgen(js_name = fromJson)]
pub fn from_json(json: &str, profile: &str) -> R<String> {
    let value = novafile_json::from_json_str(json)?;
    Ok(novafile_text::to_text(&value, profile_of(profile)?))
}

/// Answers a query such as `services[id=api].{replicas,port}`.
///
/// The answer is NOVA text with `@revision` and `@scope` directives, ready to
/// use as the base of a patch.
///
/// # Errors
///
/// Returns an error if `profile` is unknown, `src` does not parse, or the query
/// is invalid or matches nothing.
#[wasm_bindgen]
pub fn get(src: &str, query: &str, profile: &str) -> R<String> {
    let profile = profile_of(profile)?;
    Ok(novafile_patch::get(&novafile_text::parse(src)?, query)?.to_text(profile))
}

/// Applies a patch atomically to a NOVA text document and keeps its comments and layout.
///
/// With `schema` (schema source text), the patched document must conform to it.
///
/// # Errors
///
/// Returns an error if the patch does not parse, its base revision or tests do
/// not match, an operation fails, the patch names a schema that `schema` cannot
/// read, or the result does not conform to `schema`.
#[wasm_bindgen]
#[expect(clippy::needless_pass_by_value, reason = "wasm-bindgen cannot pass an optional string by reference")]
pub fn patch(src: &str, patch: &str, schema: Option<String>) -> R<String> {
    let patch = novafile_patch::parse_patch(patch)?;
    let schema = schema.as_deref().map(novafile_schema::parse_schema).transpose()?;
    if let (Some(s), Some(r)) = (&schema, &patch.schema)
        && s.reference().is_some()
    {
        s.accepts_reference(r)?;
    }

    let validate = |v: &Value| match &schema {
        Some(s) => s.validate(v).map_err(|issues| issues.iter().map(ToString::to_string).collect()),
        None => Ok(()),
    };

    Ok(novafile_patch::apply_to_source(src, &patch, &validate)?.text)
}

/// Returns a conditional patch that turns document `a` into document `b`.
///
/// # Errors
///
/// Returns an error if `a` or `b` does not parse.
#[wasm_bindgen]
pub fn diff(a: &str, b: &str) -> R<String> {
    Ok(novafile_patch::diff(&novafile_text::parse(a)?, &novafile_text::parse(b)?).to_string())
}

/// Validates a document against a schema and returns the resolved document.
///
/// The resolved document has defaults filled in and is written in the given `profile`.
///
/// # Errors
///
/// Returns an error if `profile` is unknown, `src` or `schema` does not parse, the
/// document names a schema that `schema` cannot read, or the document does not
/// conform. The message lists one issue per line.
#[wasm_bindgen]
pub fn validate(src: &str, schema: &str, profile: &str) -> R<String> {
    let profile = profile_of(profile)?;
    let schema = novafile_schema::parse_schema(schema)?;
    let doc = novafile_text::parse_document(src)?;
    if let Some(r) = doc.directive("schema")
        && schema.reference().is_some()
    {
        schema.accepts_reference(r)?;
    }

    let resolved = schema.resolve(&doc.value()?).map_err(|issues| Error(join(&issues)))?;
    Ok(novafile_text::to_text(&resolved, profile))
}

/// Returns the revision of a document: the SHA-256 of its canonical encoding.
///
/// # Errors
///
/// Returns an error if `src` does not parse.
#[wasm_bindgen]
pub fn revision(src: &str) -> R<String> {
    Ok(novafile_value::revision(&novafile_text::parse(src)?).to_string())
}

/// Encodes a NOVA text document as one binary frame.
///
/// The frame keeps the document's `@schema` reference. A `canonical` frame is
/// deterministic: it has no string dedupe and no record tables.
///
/// # Errors
///
/// Returns an error if `src` does not parse.
#[wasm_bindgen]
pub fn encode(src: &str, canonical: bool) -> R<Vec<u8>> {
    let doc = novafile_text::parse_document(src)?;
    let frame = Frame {
        schema: doc.directive("schema").map(str::to_owned),
        value: doc.value()?,
        meta: false,
    };
    let opts = FrameOptions {
        canonical,
        dedupe_strings: !canonical,
        tables: !canonical,
        checksum: true,
    };

    Ok(novafile_binary::encode_frame(&frame, opts))
}

/// Decodes one binary frame to NOVA text in the given `profile`.
///
/// # Errors
///
/// Returns an error if `profile` is unknown, `bytes` is not a valid frame, or bytes
/// follow the frame (as in a record stream).
#[wasm_bindgen]
pub fn decode(bytes: &[u8], profile: &str) -> R<String> {
    let profile = profile_of(profile)?;
    let (frame, len) = novafile_binary::decode_frame(bytes)?;
    if len != bytes.len() {
        return Err(Error("trailing bytes after the first frame".into()));
    }

    let directives: Vec<(&str, &str)> = frame.schema.iter().map(|s| ("schema", s.as_str())).collect();
    Ok(novafile_text::document_to_text(&directives, &frame.value, profile))
}

/// Maps a profile name from JavaScript to a [`Profile`].
fn profile_of(name: &str) -> R<Profile> {
    match name {
        "human" => Ok(Profile::Human),
        "compact" => Ok(Profile::Compact),
        "canonical" => Ok(Profile::Canonical),
        _ => Err(Error(format!("unknown profile {name:?}: use human, compact or canonical"))),
    }
}

/// Joins messages into one error text, one message per line.
fn join<T: ToString>(items: &[T]) -> String {
    items.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
}
