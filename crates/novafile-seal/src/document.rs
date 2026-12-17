//! Sealing operations on NOVA source text, as tools need them: a document is opened
//! with its `@seal` lines, edited as clear values, and written back with comments and
//! layout kept and with the ciphertexts of unchanged values kept too.
//!
//! The schema is the caller's: a command-line tool finds it through catalogs, a
//! language server among the workspace's schemas.

use crate::{DataKey, Error, Identity, Recipient, Stanza};
use novafile_schema::{Schema, TypeKind};
use novafile_text::Path;
use novafile_value::Value;

/// A NOVA text document opened for sealing: its source, stored value and `@seal` lines.
pub struct Document {
    /// The source text.
    pub src: String,
    /// The stored value: sealed values stay sealed.
    pub value: Value,
    /// The data key, wrapped for each recipient.
    pub stanzas: Vec<Stanza>,
}

impl Document {
    /// Parses `src`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Format`] if `src` is not a NOVA data document or a `@seal`
    /// line is malformed.
    pub fn parse(src: &str) -> Result<Document, Error> {
        let doc = novafile_text::parse_document(src).map_err(|e| Error::Format(e.to_string()))?;
        Ok(Document {
            stanzas: crate::stanzas(&doc.directives)?,
            value: doc.value().map_err(|e| Error::Format(e.to_string()))?,
            src: src.to_owned(),
        })
    }

    /// Whether the document has `@seal` lines.
    #[must_use]
    pub fn is_sealed(&self) -> bool {
        !self.stanzas.is_empty()
    }

    /// The data key, unwrapped with one of `identities`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoKey`] if the document has no `@seal` line one of them opens.
    pub fn key(&self, identities: &[&dyn Identity]) -> Result<DataKey, Error> {
        crate::unwrap_key(&self.stanzas, identities)
    }

    /// The data key and `@seal` lines to write: the document's own, or for a document
    /// without `@seal` lines a new key wrapped for `recipients`.
    ///
    /// # Errors
    ///
    /// As [`Document::key`], [`Error::Provider`] if wrapping fails or a new key has no
    /// recipient, and [`Error::KeyLost`] if the document holds sealed values without
    /// `@seal` lines.
    pub fn key_or_new(&self, identities: &[&dyn Identity], recipients: &[&dyn Recipient]) -> Result<(DataKey, Vec<Stanza>), Error> {
        if self.is_sealed() {
            return Ok((self.key(identities)?, self.stanzas.clone()));
        }

        if self.value.contains_sealed() {
            return Err(Error::KeyLost);
        }

        if recipients.is_empty() {
            return Err(Error::Provider("a new data key needs a recipient".into()));
        }

        let key = DataKey::generate();
        let stanzas = crate::wrap_key(&key, recipients)?;
        Ok((key, stanzas))
    }

    /// The stored value with every sealed value opened and checked against `schema`,
    /// for editing: clear values where sealing would seal them pass, since the edit is
    /// sealed again.
    ///
    /// # Errors
    ///
    /// As [`crate::unseal_allowing_clear`].
    pub fn clear(&self, schema: &Schema, key: &DataKey) -> Result<Value, Error> {
        crate::unseal_allowing_clear(&self.value, schema, key)
    }

    /// `clear` sealed again: unchanged values keep their ciphertexts, new and changed
    /// ones are sealed, `@personal` ones too if the document seals them already.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `clear` does not conform to `schema`.
    pub fn reseal(&self, schema: &Schema, clear: &Value, key: &DataKey) -> Result<Value, Error> {
        schema.validate(clear).map_err(Error::Invalid)?;
        let personal = crate::seals_personal(&self.value, schema)?;
        crate::reseal(&self.value, clear, schema, key, personal)
    }

    /// The document with `new` at `path`, sealed. The path must be classified: a value
    /// that would be stored in clear is refused, since the caller meant to hide it.
    ///
    /// # Errors
    ///
    /// As [`Document::reseal`], [`Error::NoPlace`] if `path` does not reach a place for
    /// a value, and [`Error::Unclassified`] if the value would not be sealed.
    pub fn set(&self, schema: &Schema, key: &DataKey, path: &Path, new: Value) -> Result<Value, Error> {
        let clear = self.clear(schema, key)?;
        let set = novafile_patch::Patch {
            ops: vec![novafile_patch::Op {
                path: path.clone(),
                kind: novafile_patch::OpKind::Set(new),
                line: 0,
            }],
            ..novafile_patch::Patch::default()
        };
        // The patch error would quote the operation, and with it the secret.
        let clear = novafile_patch::apply_unchecked(&clear, &set)
            .map_err(|_| Error::NoPlace(path.to_string()))?
            .value;
        let sealed = self.reseal(schema, &clear, key)?;
        // Sealed, or inside a sealed value, where the path no longer reaches.
        if path.get(&sealed).is_ok_and(|v| v.as_sealed().is_none()) {
            return Err(Error::Unclassified(path.to_string()));
        }

        Ok(sealed)
    }

    /// The source text with `value` and `stanzas` as its `@seal` lines (none removes
    /// them), comments and layout kept from `layout`, or from the document if `None`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Format`] if `layout` does not parse.
    pub fn render(&self, layout: Option<&str>, value: &Value, stanzas: &[Stanza]) -> Result<String, Error> {
        let header = crate::with_seal_lines(layout.unwrap_or(&self.src), stanzas);
        novafile_text::render_preserving(&header, value, novafile_text::Profile::Human).map_err(|e| Error::Format(e.to_string()))
    }
}

/// The value that the text `raw` stands for at `path`: the text itself where the schema
/// expects a string (or bytes, a timestamp, a duration, which resolve from strings),
/// else `raw` read as a NOVA flow value, so `4711` is an int for a `u16`. Text that
/// reads as a string, or not at all, stays as typed; resolution checks its type.
#[must_use]
pub fn input_value(schema: &Schema, path: &Path, raw: &str) -> Value {
    let stringy = schema.type_at(path).is_some_and(|(t, _)| {
        matches!(
            schema.deref(&t).0.kind,
            TypeKind::String | TypeKind::Bytes | TypeKind::Timestamp | TypeKind::Duration | TypeKind::Literal(_)
        )
    });
    if stringy {
        return Value::String(raw.to_owned());
    }

    // Text that reads as a string (or not at all) stays as typed: parsing would drop a
    // `#…` "comment" or quotes from a secret. Resolution checks the type afterwards.
    match novafile_text::parse_flow(raw) {
        Ok(v) if !matches!(v, Value::String(_)) => v,
        _ => Value::String(raw.to_owned()),
    }
}
