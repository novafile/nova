//! Sealed values (proposal 0012) and configuration layers (proposal 0010) for JavaScript.
//!
//! The exports are key-level: JavaScript unwraps the data key itself, with
//! [`age_unwrap`] or with any key service it reaches (a KMS, a vault, a password
//! manager), and passes the 32 key bytes to [`unseal_with_key`]. No call does I/O or
//! needs a callback. Stanzas cross the boundary as plain `{ kind, params, body, label }`
//! objects; the native functions take and return [`Stanza`]s.

use crate::error::Error;
use crate::{ErrorKind, R, profile_of};
use js_sys::{Array, Object, Reflect, Uint8Array};
use novafile_schema::Schema;
#[cfg(feature = "age")]
use novafile_seal::{AgeIdentity, AgeRecipient, Recipient};
use novafile_seal::{DataKey, Identity, Stanza};
use novafile_text::Document;
use novafile_value::Value;
use wasm_bindgen::prelude::*;

/// The 32 bytes of `key` as a data key.
fn key_of(key: &[u8]) -> R<DataKey> {
    DataKey::from_bytes(key).map_err(|e| Error::new(ErrorKind::Argument, "key", e.to_string()))
}

/// The age identity in the identity file text `text`, if given, as a list of identities.
fn identities_of(text: Option<&str>) -> R<Vec<Box<dyn Identity>>> {
    let Some(text) = text else { return Ok(Vec::new()) };
    #[cfg(feature = "age")]
    {
        let id = AgeIdentity::parse(text).map_err(|e| Error::new(ErrorKind::Argument, "identity", e.to_string()))?;
        Ok(vec![Box::new(id)])
    }
    #[cfg(not(feature = "age"))]
    {
        let _ = text;
        Err(Error::new(ErrorKind::Argument, "identity", "this build has no age support"))
    }
}

/// The document `src` and the parsed `schema`, checked to be the schema the document names.
fn open(src: &str, schema: &str) -> R<(Document, Schema, Value)> {
    let schema = novafile_schema::parse_schema(schema).map_err(|e| Error::schema(&e))?;
    let doc = novafile_text::parse_document(src).map_err(|e| Error::parse("src", &e))?;
    if let Some(r) = doc.directive("schema")
        && schema.reference().is_some()
    {
        schema.accepts_reference(r).map_err(|m| Error::new(ErrorKind::Reference, "src", m))?;
    }

    let value = doc.value().map_err(|e| Error::parse("src", &e))?;
    Ok((doc, schema, value))
}

/// `s` as a plain JavaScript object `{ kind, params, body, label }`.
fn stanza_to_js(s: &Stanza) -> JsValue {
    let o = Object::new();
    // Setting a property on a fresh plain object cannot fail.
    let _ = Reflect::set(&o, &"kind".into(), &s.kind.as_str().into());
    let params: Array = s.params.iter().map(|(k, v)| Array::of2(&k.as_str().into(), &v.as_str().into())).collect();
    let _ = Reflect::set(&o, &"params".into(), &params.into());
    let _ = Reflect::set(&o, &"body".into(), &Uint8Array::from(&s.body[..]).into());
    let _ = Reflect::set(&o, &"label".into(), &s.label.as_str().into());
    o.into()
}

/// A stanza from a JavaScript object `{ kind, params?, body, label? }`.
fn stanza_from_js(v: &JsValue) -> R<Stanza> {
    let bad = || {
        Error::new(
            ErrorKind::Argument,
            "stanzas",
            "a stanza is { kind: string, params?: [string, string][], body: Uint8Array, label?: string }",
        )
    };
    let get = |k: &str| Reflect::get(v, &k.into()).map_err(|_| bad());
    let kind = get("kind")?.as_string().ok_or_else(bad)?;
    let mut params = Vec::new();
    let list = get("params")?;
    if !list.is_undefined() {
        for pair in list.dyn_into::<Array>().map_err(|_| bad())?.iter() {
            let pair = pair.dyn_into::<Array>().map_err(|_| bad())?;
            params.push((pair.get(0).as_string().ok_or_else(bad)?, pair.get(1).as_string().ok_or_else(bad)?));
        }
    }

    let body = get("body")?.dyn_into::<Uint8Array>().map_err(|_| bad())?.to_vec();
    let label = get("label")?.as_string().unwrap_or_default();
    let stanza = Stanza { kind, params, body, label };
    // The `@seal` line must read back as the same stanza: a valid kind and parameters.
    match Stanza::parse(&stanza.to_arg()) {
        Ok(back) if back == stanza => Ok(stanza),
        Ok(_) => Err(bad()),
        Err(e) => Err(Error::new(ErrorKind::Argument, "stanzas", e.to_string())),
    }
}

/// Returns a new random data key: 32 bytes.
#[wasm_bindgen(js_name = generateKey)]
#[must_use]
pub fn generate_key() -> Vec<u8> {
    DataKey::generate().as_bytes().to_vec()
}

/// The `@seal` lines of a document: its data key, wrapped for each recipient.
///
/// # Errors
///
/// Returns an error if `src` does not parse or a `@seal` line is malformed.
pub fn stanzas(src: &str) -> R<Vec<Stanza>> {
    let doc = novafile_text::parse_document(src).map_err(|e| Error::parse("src", &e))?;
    novafile_seal::stanzas(&doc.directives).map_err(|e| Error::seal("src", e))
}

/// Returns the `@seal` lines of a document as `{ kind, params, body, label }` objects.
///
/// # Errors
///
/// As [`stanzas`].
#[wasm_bindgen(js_name = stanzas, unchecked_return_type = "SealStanza[]")]
pub fn stanzas_js(src: &str) -> R<JsValue> {
    Ok(stanzas(src)?.iter().map(stanza_to_js).collect::<Array>().into())
}

#[cfg(feature = "age")]
/// `key` wrapped for the age recipient `recipient` (`age1…`).
///
/// # Errors
///
/// Returns an error if `key` is not 32 bytes or `recipient` is not an age recipient.
pub fn age_wrap(key: &[u8], recipient: &str) -> R<Stanza> {
    let r: AgeRecipient = recipient
        .parse()
        .map_err(|e: novafile_seal::Error| Error::new(ErrorKind::Argument, "recipient", e.to_string()))?;
    r.wrap(&key_of(key)?).map_err(|e| Error::seal("recipient", e))
}

#[cfg(feature = "age")]
/// Returns `key` wrapped for the age recipient `recipient` (`age1…`), as a stanza object.
///
/// # Errors
///
/// As [`age_wrap`].
#[wasm_bindgen(js_name = ageWrap, unchecked_return_type = "SealStanza")]
pub fn age_wrap_js(key: &[u8], recipient: &str) -> R<JsValue> {
    Ok(stanza_to_js(&age_wrap(key, recipient)?))
}

#[cfg(feature = "age")]
/// Unwraps the data key of the sealed document `src` with an age identity: the text of
/// an identity file, with one or more `AGE-SECRET-KEY-1…` lines.
///
/// # Errors
///
/// Returns an error if `src` does not parse, `identity` holds no identity, or no
/// `@seal` line is for it.
#[wasm_bindgen(js_name = ageUnwrap)]
pub fn age_unwrap(src: &str, identity: &str) -> R<Vec<u8>> {
    let st = stanzas(src)?;
    let id = AgeIdentity::parse(identity).map_err(|e| Error::new(ErrorKind::Argument, "identity", e.to_string()))?;
    let key = novafile_seal::unwrap_key(&st, &[&id as &dyn Identity]).map_err(|e| Error::seal("identity", e))?;
    Ok(key.as_bytes().to_vec())
}

/// Returns the sealed document `src` with its values in clear and without `@seal`
/// lines, comments and layout kept. The clear values are checked against `schema`.
/// Write-only values (proposal 0012.4.4) open with the age `identity`, if given.
///
/// # Errors
///
/// Returns an error if `src` or `schema` does not parse, `key` is not the document's
/// data key, a sealed value was changed or moved, a write-only value has no identity
/// that opens it, or the clear document does not conform.
#[wasm_bindgen(js_name = unsealWithKey)]
#[expect(clippy::needless_pass_by_value, reason = "wasm-bindgen passes an optional JavaScript string by value")]
pub fn unseal_with_key(src: &str, schema: &str, key: &[u8], identity: Option<String>) -> R<String> {
    let (_, schema, value) = open(src, schema)?;
    let owned = identities_of(identity.as_deref())?;
    let ids: Vec<&dyn Identity> = owned.iter().map(AsRef::as_ref).collect();
    let clear = novafile_seal::unseal_with(&value, &schema, Some(&key_of(key)?), &ids).map_err(|e| Error::seal("src", e))?;
    let header = novafile_seal::with_seal_lines(src, &[]);
    novafile_text::render_preserving(&header, &clear, novafile_text::Profile::Human).map_err(|e| Error::parse("src", &e))
}

/// The key a reference has in [`references`] and in the object [`resolve_references`]
/// takes: `env:NAME` or `file:PATH`.
fn reference_key(r: novafile_value::Reference<'_>) -> String {
    match r {
        novafile_value::Reference::Env(n) => format!("env:{n}"),
        novafile_value::Reference::File(p) => format!("file:{p}"),
    }
}

/// The `@env` and `@file` references of `src` (proposal 0013), each once, as
/// `env:NAME` and `file:PATH`: fetch these, then pass them to [`resolve_references`].
///
/// # Errors
///
/// Returns an error if `src` does not parse.
#[wasm_bindgen]
pub fn references(src: &str) -> R<Vec<String>> {
    let doc = novafile_text::parse_document(src).map_err(|e| Error::parse("src", &e))?;
    let value = doc.value().map_err(|e| Error::parse("src", &e))?;
    Ok(novafile_seal::references(&value).into_iter().map(reference_key).collect())
}

/// The document `src` with each `@env` and `@file` reference replaced by its text in
/// `fetched`, an object from `env:NAME` and `file:PATH` keys (see [`references`]) to
/// strings, typed by `schema` and checked against it. A file's or variable's one
/// trailing newline is dropped. Your code reads the environment and the files: this call
/// does no I/O.
///
/// # Errors
///
/// Returns an error if `src` or `schema` does not parse, a reference is missing from
/// `fetched` or names one of nova's own keys, or the result does not conform.
#[wasm_bindgen(js_name = resolveReferences)]
pub fn resolve_references(src: &str, schema: &str, #[wasm_bindgen(unchecked_param_type = "Record<string, string>")] fetched: &JsValue) -> R<String> {
    let (_, schema, value) = open(src, schema)?;
    let out = novafile_seal::resolve_references(&value, Some(&schema), &mut |r| {
        Reflect::get(fetched, &reference_key(r).into())
            .ok()
            .and_then(|v| v.as_string())
            .ok_or_else(|| "is not in the fetched values".to_owned())
    })
    .map_err(|e| match e {
        novafile_seal::Error::Reference(m) => Error::new(ErrorKind::Argument, "fetched", m),
        e => Error::seal("src", e),
    })?;
    schema.resolve(&out).map_err(|i| Error::invalid("src", &i))?;
    novafile_text::render_preserving(src, &out, novafile_text::Profile::Human).map_err(|e| Error::parse("src", &e))
}

/// The document `src` with every `@secret` value that is still in clear sealed under
/// `key`, and with `personal` every `@personal` value too. Sealed values are kept as
/// they are. `stanzas` become the document's `@seal` lines; without them the
/// document's own are kept.
///
/// # Errors
///
/// Returns an error if `src` or `schema` does not parse, `key` is not 32 bytes, or the
/// document does not conform.
pub fn seal_with_key(src: &str, schema: &str, key: &[u8], stanzas: Option<Vec<Stanza>>, personal: bool) -> R<String> {
    let (doc, schema, value) = open(src, schema)?;
    let sealed = novafile_seal::seal(&value, &schema, &key_of(key)?, personal).map_err(|e| Error::seal("src", e))?;
    let lines = match stanzas {
        Some(s) => s,
        None => novafile_seal::stanzas(&doc.directives).map_err(|e| Error::seal("src", e))?,
    };

    let header = novafile_seal::with_seal_lines(src, &lines);
    novafile_text::render_preserving(&header, &sealed, novafile_text::Profile::Human).map_err(|e| Error::parse("src", &e))
}

/// Seals every `@secret` value of `src` that is still in clear, and with `personal`
/// every `@personal` value too, under `key`. `stanzas` (`{ kind, params, body, label }`
/// objects) become the document's `@seal` lines; without them its own are kept.
///
/// # Errors
///
/// As [`seal_with_key`], and if a stanza is not such an object.
#[wasm_bindgen(js_name = sealWithKey)]
pub fn seal_with_key_js(
    src: &str,
    schema: &str,
    key: &[u8],
    #[wasm_bindgen(unchecked_optional_param_type = "SealStanza[]")] stanzas: Option<Array>,
    #[wasm_bindgen(unchecked_optional_param_type = "boolean")] personal: Option<bool>,
) -> R<String> {
    let stanzas = stanzas.map(|a| a.iter().map(|v| stanza_from_js(&v)).collect::<R<Vec<_>>>()).transpose()?;
    seal_with_key(src, schema, key, stanzas, personal.unwrap_or(false))
}

/// Merges the configuration layer `upper` over `lower`: records and maps merge key by
/// key, everything else in `upper` replaces what `lower` has (proposal 0010). The
/// result keeps the directives, comments and layout of `lower`.
///
/// # Errors
///
/// Returns an error if `profile` is unknown or either document does not parse.
#[wasm_bindgen]
pub fn merge(lower: &str, upper: &str, #[wasm_bindgen(unchecked_optional_param_type = "Profile")] profile: Option<String>) -> R<String> {
    let profile = profile_of(profile)?;
    let mut merged = novafile_text::parse(lower).map_err(|e| Error::parse("lower", &e))?;
    merged.merge(novafile_text::parse(upper).map_err(|e| Error::parse("upper", &e))?);
    novafile_text::render_preserving(lower, &merged, profile).map_err(|e| Error::parse("lower", &e))
}

/// Validates one configuration layer: like `validate`, but every field may be absent,
/// record rules are not checked and defaults are not filled in (proposal 0010).
///
/// # Errors
///
/// As `validate`.
#[wasm_bindgen(js_name = validatePartial)]
pub fn validate_partial(src: &str, schema: &str, #[wasm_bindgen(unchecked_optional_param_type = "Profile")] profile: Option<String>) -> R<String> {
    let profile = profile_of(profile)?;
    let (_, schema, value) = open(src, schema)?;
    let resolved = schema.resolve_partial(&value).map_err(|issues| Error::invalid("src", &issues))?;
    Ok(novafile_text::to_text(&resolved, profile))
}
