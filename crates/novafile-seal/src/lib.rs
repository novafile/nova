//! Sealed values (proposal 0012): classified values encrypted in place.
//!
//! A schema classifies values (`@secret`, `@personal`, proposal 0009). Sealing
//! replaces each classified value of a document with `@sealed("…")`: the
//! canonical encoding of the value, encrypted with XChaCha20-Poly1305 under a
//! random per-document [`DataKey`]. The associated data binds each ciphertext to
//! the schema's name and the value's stable path, so it cannot be moved to
//! another field or document. The data key itself is stored wrapped for each
//! recipient in `@seal` header lines ([`Stanza`]).
//!
//! The core is key-level and does no I/O: [`stanzas`] reads the header,
//! the caller unwraps the key (with an [`Identity`], a KMS call, or anything
//! else), and [`unseal`] decrypts. [`Recipient`] and [`Identity`] are the
//! pluggable providers; the `age` feature adds [`AgeRecipient`] and
//! [`AgeIdentity`].
//!
//! ```
//! # use novafile_seal::{DataKey, seal, unseal};
//! let schema = novafile_schema::parse_schema("@schema acme.example/app@1.0.0\n@root App\nrecord App:\n  token: string @secret\n  port: u16\n").unwrap();
//! let doc = novafile_text::parse("token: hunter2\nport: 8080\n").unwrap();
//! let key = DataKey::generate();
//! let sealed = seal(&doc, &schema, &key, false).unwrap();
//! assert!(!novafile_text::to_text(&sealed, novafile_text::Profile::Human).contains("hunter2"));
//! assert_eq!(unseal(&sealed, &schema, &key).unwrap(), doc);
//! ```

#[cfg(feature = "age")]
mod age_provider;
mod document;
mod psk_provider;
mod references;

#[cfg(feature = "age")]
pub use age_provider::{AGE_KIND, AgeIdentity, AgeRecipient, parse_recipients};
pub use document::{Document, input_value};
pub use psk_provider::{PSK_KIND, PskKey};
pub use references::{Sources, references, resolve_references, without_newline};
#[cfg(feature = "passphrase")]
mod passphrase_provider;
#[cfg(feature = "passphrase")]
pub use passphrase_provider::{ARGON2ID_KIND, PassphraseKey};

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, Generate as _, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use novafile_schema::{Class, Schema};
use novafile_text::Path;
use novafile_text::ast::Directive;
use novafile_value::Value;
use std::fmt;

/// The name of the header directive that holds wrapped data keys.
pub const SEAL_DIRECTIVE: &str = "seal";

/// The cipher suite of sealed values: the first byte of every payload (proposal
/// 0012.4.2). Suite 1 is XChaCha20-Poly1305 with a 24-byte random nonce over the
/// canonical binary encoding, with the associated data of [`aad`]. It is read, not
/// written. Readers reject suites they do not know, by number, so a new suite can be
/// added without guessing.
pub const SUITE_XCHACHA20_POLY1305: u8 = 1;

/// Suite 2, written by default: as suite 1, with the data key's id before the nonce
/// and the plaintext padded to a multiple of 32 bytes.
pub const SUITE_KEYED_PADDED: u8 = 2;

/// Suite 3, written without the data key: the padded plaintext under a random value
/// key, wrapped as one age file per recipient (proposal 0012.4.4).
pub const SUITE_WRITE_ONLY: u8 = 3;

/// Length of a data key id in a suite 2 payload.
const KEY_ID_LEN: usize = 12;

/// Suites 2 and 3 pad plaintexts to a multiple of this many bytes.
const PAD: usize = 32;

/// Length of an XChaCha20-Poly1305 nonce.
pub(crate) const NONCE_LEN: usize = 24;

/// An error while sealing, unsealing or handling keys.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The document does not conform to its schema; resolution decides what is classified.
    Invalid(Vec<novafile_schema::Issue>),
    /// A sealed value at `path` failed to decrypt: wrong key, or a payload that was
    /// changed or moved from another place.
    Decrypt(String),
    /// A sealed value is in a place without a class, or opens to a value that resolves
    /// through an unclassified type; the path, if known.
    Unplaced(String),
    /// No identity could unwrap the data key from any stanza.
    NoKey,
    /// A malformed `@seal` line, key or payload.
    Format(String),
    /// A key provider failed.
    Provider(String),
    /// A value set at this path would be stored in clear: the schema does not classify it.
    Unclassified(String),
    /// A sealed document holds clear values where sealing would seal them: someone
    /// without the key wrote them, or they were never sealed. The paths.
    Clear(Vec<String>),
    /// The document holds sealed values but no `@seal` line: a new data key would make
    /// them unreadable for good.
    KeyLost,
    /// The path reaches no place for a value.
    NoPlace(String),
    /// An `@file` or `@env` reference (proposal 0013) could not be fetched or typed;
    /// the message names the reference, never its content.
    Reference(String),
    /// A suite 2 value at `path` names another data key than the one given: sealed
    /// under a key that a rotation replaced. Both key ids.
    OtherKey {
        /// The stable path of the value.
        path: String,
        /// The id of the key the value was sealed under.
        found: String,
        /// The id of the key given.
        expected: String,
    },
    /// A write-only value (suite 3) at this path, and no age identity that opens it.
    WriteOnly(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Invalid(issues) => {
                f.write_str("document does not conform to its schema:")?;
                for i in issues {
                    write!(f, "\n  {i}")?;
                }

                Ok(())
            }
            Error::Decrypt(p) => write!(
                f,
                "sealed value at {p} does not decrypt: wrong key, or the value was changed or moved, or sealed under another data key (a branch merged after a rotation; seal it again from its clear value)"
            ),
            Error::Unplaced(p) if p.is_empty() => f.write_str("sealed value in a place without a class"),
            Error::Unplaced(p) => write!(f, "sealed value at {p} opens to a value whose type is not classified"),
            Error::NoKey => f.write_str("no identity unwraps the data key of any @seal line"),
            Error::Format(m) => write!(f, "malformed sealed data: {m}"),
            Error::Provider(m) => write!(f, "key provider: {m}"),
            Error::Unclassified(p) => write!(f, "{p} is not classified by the schema, so it would be stored in clear"),
            Error::Clear(paths) => write!(
                f,
                "{} hold(s) a clear value where this sealed document seals values; someone without the key may have written it. Check it, then seal it with `nvf seal`",
                paths.join(", ")
            ),
            Error::KeyLost => f.write_str(
                "the document holds sealed values but no @seal line, so their key is lost; restore the @seal lines (from version control) instead of sealing under a new key",
            ),
            Error::NoPlace(p) => write!(f, "{p} reaches no place for a value"),
            Error::Reference(m) => f.write_str(m),
            Error::OtherKey { path, found, expected } => write!(
                f,
                "sealed value at {path} was sealed under another data key ({found}; this document's is {expected}): a branch merged after a rotation, or a value copied from another document; seal it again from its clear value"
            ),
            Error::WriteOnly(p) => write!(
                f,
                "sealed value at {p} was written for the age recipients only; open the document with an age identity, or seal it again with one"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// `text` for messages: kept if short, else its first 20 and last 8 characters.
#[must_use]
pub fn short(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 40 {
        return text.to_owned();
    }

    let head: String = chars[..20].iter().collect();
    let tail: String = chars[chars.len() - 8..].iter().collect();
    format!("{head}…{tail}")
}

/// A 256-bit data key. Its `Debug` output never shows the key.
#[derive(Clone, PartialEq, Eq)]
pub struct DataKey([u8; 32]);

impl DataKey {
    /// A fresh random key.
    #[must_use]
    pub fn generate() -> DataKey {
        DataKey(<[u8; 32]>::generate())
    }

    /// The key from its 32 bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Format`] if `bytes` is not 32 bytes long.
    pub fn from_bytes(bytes: &[u8]) -> Result<DataKey, Error> {
        bytes
            .try_into()
            .map(DataKey)
            .map_err(|_| Error::Format(format!("a data key has 32 bytes, not {}", bytes.len())))
    }

    /// The key's bytes, to wrap them for a recipient.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// A short public name of this key, `k:` and 16 base64url characters of a SHA-256
    /// over it: tools pin it to notice when a document's key was replaced. It reveals
    /// nothing about the key.
    #[must_use]
    pub fn id(&self) -> String {
        key_id_text(&self.id_bytes())
    }

    /// The id's 12 bytes, as suite 2 payloads carry them.
    fn id_bytes(&self) -> [u8; KEY_ID_LEN] {
        use sha2::Digest as _;
        let digest = sha2::Sha256::new().chain_update(b"nova-data-key-id/1\0").chain_update(self.0).finalize();
        let mut id = [0; KEY_ID_LEN];
        id.copy_from_slice(&digest[..KEY_ID_LEN]);
        id
    }
}

impl fmt::Debug for DataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DataKey(…)")
    }
}

/// The data key wrapped for one recipient: one `@seal <kind>[(<params>)] <body> [<label>]` line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stanza {
    /// Which provider can unwrap it, such as `age`, `psk` or `aws-kms`: lowercase
    /// letters, digits and `-`.
    pub kind: String,
    /// The mechanism's parameters, in order: `argon2id(m=65536,t=3,p=4,salt=…)`,
    /// `psk(id=deploy)`. Names are lowercase letters, digits, `-` and `_`; values have
    /// no whitespace, `,`, `(` or `)`. Providers bind them into the wrapped key, see
    /// [`Stanza::mechanism`].
    pub params: Vec<(String, String)>,
    /// The wrapped key, opaque to everything but its provider.
    pub body: Vec<u8>,
    /// Who it is for, for people reading the header (a public key or key ARN). Not used to unwrap.
    pub label: String,
}

impl Stanza {
    /// Parse the argument of a `@seal` line: kind with optional parameters, base64
    /// body, optional label.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Format`] if the kind or a parameter is malformed or the body
    /// is not base64.
    pub fn parse(arg: &str) -> Result<Stanza, Error> {
        let arg = arg.trim();
        let name_end = arg.find(|c: char| c == '(' || c.is_whitespace()).unwrap_or(arg.len());
        let kind = &arg[..name_end];
        if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(Error::Format("@seal needs a kind such as `age`: lowercase letters, digits and `-`".into()));
        }

        let (params, rest) = match arg[name_end..].strip_prefix('(') {
            Some(inner) => {
                let close = inner.find(')').ok_or_else(|| Error::Format(format!("@seal {kind}( is not closed")))?;
                (parse_params(&inner[..close])?, &inner[close + 1..])
            }
            None => (Vec::new(), &arg[name_end..]),
        };

        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return Err(Error::Format(format!("@seal {kind}: expected a space before the body")));
        }

        let mut parts = rest.trim_start().splitn(2, char::is_whitespace);
        // An empty body writes as nothing, so a missing body reads as empty.
        let body = base64::engine::general_purpose::STANDARD
            .decode(parts.next().unwrap_or_default())
            .map_err(|e| Error::Format(format!("@seal body is not base64: {e}")))?;
        Ok(Stanza {
            kind: kind.to_owned(),
            params,
            body,
            label: parts.next().unwrap_or_default().trim().to_owned(),
        })
    }

    /// The kind with its parameters, as written: `age`, `psk(id=deploy)`. Providers
    /// use it as associated data of the wrapped key, so a changed parameter makes
    /// unwrapping fail instead of silently weakening it.
    #[must_use]
    pub fn mechanism(&self) -> String {
        if self.params.is_empty() {
            return self.kind.clone();
        }

        let params: Vec<String> = self.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
        format!("{}({})", self.kind, params.join(","))
    }

    /// The label for messages: a long one (a post-quantum recipient has about 2000
    /// characters) shortened to its start and end, enough to tell keys apart.
    #[must_use]
    pub fn short_label(&self) -> String {
        short(&self.label)
    }

    /// The value of the parameter `name`.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The argument of this stanza's `@seal` line.
    #[must_use]
    pub fn to_arg(&self) -> String {
        let body = base64::engine::general_purpose::STANDARD.encode(&self.body);
        if self.label.is_empty() {
            format!("{} {body}", self.mechanism())
        } else {
            format!("{} {body} {}", self.mechanism(), self.label)
        }
    }
}

/// The parameters between the parentheses of a `@seal` kind: `name=value`, separated by commas.
fn parse_params(text: &str) -> Result<Vec<(String, String)>, Error> {
    let mut out: Vec<(String, String)> = Vec::new();
    for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let (name, value) = item
            .split_once('=')
            .ok_or_else(|| Error::Format(format!("@seal parameter `{item}` is not name=value")))?;
        let (name, value) = (name.trim(), value.trim());
        let name_ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !name_ok || value.is_empty() || value.contains(char::is_whitespace) {
            return Err(Error::Format(format!("@seal parameter `{item}` is malformed")));
        }

        if out.iter().any(|(n, _)| n == name) {
            return Err(Error::Format(format!("@seal parameter `{name}` is repeated")));
        }

        out.push((name.to_owned(), value.to_owned()));
    }

    Ok(out)
}

/// Wraps data keys: the public half of a key provider.
pub trait Recipient {
    /// The data key wrapped for this recipient.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Provider`] if wrapping fails.
    fn wrap(&self, key: &DataKey) -> Result<Stanza, Error>;
}

/// Unwraps data keys: the private half of a key provider.
pub trait Identity {
    /// The data key in `stanza`, or `None` if the stanza is of another kind or for
    /// another recipient.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Provider`] if the stanza is for this identity but unwrapping fails.
    fn unwrap(&self, stanza: &Stanza) -> Result<Option<DataKey>, Error>;
}

/// The stanzas of a document's `@seal` lines.
///
/// # Errors
///
/// Returns [`Error::Format`] if a line is malformed.
pub fn stanzas(directives: &[Directive]) -> Result<Vec<Stanza>, Error> {
    directives.iter().filter(|d| d.name == SEAL_DIRECTIVE).map(|d| Stanza::parse(&d.arg)).collect()
}

/// The key wrapped for every recipient.
///
/// # Errors
///
/// Returns the first provider error.
pub fn wrap_key(key: &DataKey, recipients: &[&dyn Recipient]) -> Result<Vec<Stanza>, Error> {
    recipients.iter().map(|r| r.wrap(key)).collect()
}

/// The data key from the first stanza that one of `identities` unwraps.
///
/// # Errors
///
/// Returns [`Error::NoKey`] if none does, or the first provider error.
pub fn unwrap_key(stanzas: &[Stanza], identities: &[&dyn Identity]) -> Result<DataKey, Error> {
    unwrap_key_at(stanzas, identities).map(|(k, _)| k)
}

/// At most this many `argon2id` stanzas are tried per document: each costs up to
/// 256 MiB and seconds, and anyone who can write the file can add them.
const MAX_PASSPHRASE_TRIES: usize = 2;

/// The data key and the index of the stanza that held it. A stanza that fails (junk,
/// another key, a wrong passphrase) does not stop the others from being tried; its
/// error is reported only if none unwraps.
///
/// # Errors
///
/// As [`unwrap_key`].
pub fn unwrap_key_at(stanzas: &[Stanza], identities: &[&dyn Identity]) -> Result<(DataKey, usize), Error> {
    let mut first_error = None;
    let mut passphrase_tries = 0;
    for (n, s) in stanzas.iter().enumerate() {
        if s.kind == "argon2id" {
            passphrase_tries += 1;
            if passphrase_tries > MAX_PASSPHRASE_TRIES {
                continue;
            }
        }

        for i in identities {
            match i.unwrap(s) {
                Ok(Some(k)) => return Ok((k, n)),
                Ok(None) => {}
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
    }

    Err(first_error.unwrap_or(Error::NoKey))
}

/// Every classified place of `v`, with its path in `v`, its stable path and its class.
fn marks(v: &Value, schema: &Schema) -> Result<Vec<(Path, Path, Class)>, Error> {
    schema.classify_stable(v).map_err(Error::Invalid)
}

/// The places of `v` to seal: those of class `@secret`, and `@personal` too if
/// `personal`, outermost only, since a container is sealed whole. A place of a class
/// that is not sealed is no container: a `@secret` field of a `@personal` record is
/// sealed on its own when personal values are not.
pub(crate) fn sealing_places(v: &Value, schema: &Schema, personal: bool) -> Result<Vec<(Path, Path)>, Error> {
    places(v, schema, personal)
}

/// The outermost places sealing seals, with their stable paths.
fn places(v: &Value, schema: &Schema, personal: bool) -> Result<Vec<(Path, Path)>, Error> {
    let marks: Vec<(Path, Path, Class)> = marks(v, schema)?.into_iter().filter(|(_, _, c)| personal || *c == Class::Secret).collect();
    let inner = |p: &Path| marks.iter().any(|(q, _, _)| q.0.len() < p.0.len() && p.0.starts_with(&q.0));
    Ok(marks.iter().filter(|(p, _, _)| !inner(p)).map(|(p, s, _)| (p.clone(), s.clone())).collect())
}

/// Whether `v` is a clear value that sealing would seal: not sealed, not `null`, and not
/// an `@file`/`@env` reference (proposal 0013), whose value is never in the document.
#[must_use]
pub fn is_clear(v: &Value) -> bool {
    v.as_sealed().is_none() && v.as_reference().is_none() && !matches!(v, Value::Null)
}

/// The paths of classified values that `v` holds in clear, among those that
/// [`seal`] with `personal` would seal. `null` and references are not sealed, so they
/// do not count.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `v` does not conform to `schema`.
pub fn clear_places(v: &Value, schema: &Schema, personal: bool) -> Result<Vec<Path>, Error> {
    Ok(places(v, schema, personal)?
        .into_iter()
        .filter(|(p, _)| p.get(v).is_ok_and(is_clear))
        .map(|(p, _)| p)
        .collect())
}

/// A key id as text: `k:` and its bytes in unpadded base64url.
fn key_id_text(id: &[u8]) -> String {
    format!("k:{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id))
}

/// The cipher suite of a sealed payload, if it has one.
#[must_use]
pub fn payload_suite(payload: &[u8]) -> Option<u8> {
    payload.first().copied()
}

/// The sealed payloads in `v`, in document order, sealed ones inside them not included.
#[must_use]
pub fn payloads(v: &Value) -> Vec<&[u8]> {
    fn visit<'a>(v: &'a Value, out: &mut Vec<&'a [u8]>) {
        if let Some(p) = v.as_sealed() {
            out.push(p);
            return;
        }

        match v {
            Value::Record(r) => r.iter().for_each(|(_, x)| visit(x, out)),
            Value::List(xs) | Value::Tuple(xs) | Value::Set(xs) => xs.iter().for_each(|x| visit(x, out)),
            Value::Map(entries) => entries.iter().for_each(|(k, x)| {
                visit(k, out);
                visit(x, out);
            }),
            Value::Variant(_, Some(p)) => visit(p, out),
            _ => {}
        }
    }

    let mut out = Vec::new();
    visit(v, &mut out);
    out
}

/// The id of the data key a suite 2 payload was sealed under (`k:…`), readable without
/// the key: lint finds documents whose values name more than one key.
#[must_use]
pub fn payload_key_id(payload: &[u8]) -> Option<String> {
    match payload {
        [SUITE_KEYED_PADDED, rest @ ..] => rest.get(..KEY_ID_LEN).map(key_id_text),
        _ => None,
    }
}

/// `plain` padded to a multiple of [`PAD`] bytes: `%x80`, then zeros (ISO/IEC 7816-4).
fn pad(mut plain: Vec<u8>) -> Vec<u8> {
    plain.push(0x80);
    plain.resize(plain.len().div_ceil(PAD) * PAD, 0);
    plain
}

/// `padded` without its padding.
fn unpad(padded: &[u8]) -> Result<&[u8], Error> {
    let zeros = padded.iter().rev().take_while(|b| **b == 0).count();
    match padded.len().checked_sub(zeros + 1) {
        Some(end) if zeros < PAD && padded[end] == 0x80 => Ok(&padded[..end]),
        _ => Err(Error::Format("sealed value has malformed padding".into())),
    }
}

/// XChaCha20-Poly1305 under `key`: `nonce ‖ ciphertext`.
fn encrypt(key: &[u8; 32], plain: &[u8], aad: &[u8]) -> Result<Vec<u8>, Error> {
    let nonce = XNonce::generate();
    let ct = XChaCha20Poly1305::new(key.into())
        .encrypt(&nonce, Payload { msg: plain, aad })
        .map_err(|_| Error::Format("encryption failed".into()))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// The plaintext of `nonce ‖ ciphertext` under `key`, or `None` if it does not decrypt.
fn decrypt(key: &[u8; 32], data: &[u8], aad: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    let Some((nonce, ct)) = data.split_first_chunk::<NONCE_LEN>() else {
        return Err(Error::Format("sealed payload is too short".into()));
    };

    Ok(XChaCha20Poly1305::new(key.into()).decrypt(&XNonce::from(*nonce), Payload { msg: ct, aad }).ok())
}

/// The associated data of the value at stable path `at` under `schema`, for `suite`.
fn aad(suite: u8, schema: &Schema, at: &Path) -> Vec<u8> {
    let mut a = format!("nova-sealed/{suite}\0").into_bytes();
    a.extend_from_slice(schema.name.as_deref().unwrap_or_default().as_bytes());
    a.push(0);
    a.extend_from_slice(at.to_string().as_bytes());
    a
}

/// `value` sealed under `key` for the place `at`, in suite 2.
///
/// # Errors
///
/// Returns [`Error::Format`] if encryption fails.
pub fn seal_value(value: &Value, schema: &Schema, at: &Path, key: &DataKey) -> Result<Value, Error> {
    let body = encrypt(&key.0, &pad(novafile_value::canonical_bytes(value)), &aad(SUITE_KEYED_PADDED, schema, at))?;
    let mut out = Vec::with_capacity(1 + KEY_ID_LEN + body.len());
    out.push(SUITE_KEYED_PADDED);
    out.extend_from_slice(&key.id_bytes());
    out.extend_from_slice(&body);
    Ok(Value::sealed(out))
}

/// `value` sealed for the place `at` without the data key (suite 3): under a random
/// value key, wrapped for each of `recipients`, which must wrap as age files.
///
/// # Errors
///
/// Returns [`Error::Provider`] if there is no recipient, more than 255, or one that is
/// not an age recipient.
pub fn seal_value_write_only(value: &Value, schema: &Schema, at: &Path, recipients: &[&dyn Recipient]) -> Result<Value, Error> {
    let count = u8::try_from(recipients.len())
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::Provider("a write-only value needs 1 to 255 age recipients".into()))?;
    let value_key = DataKey::generate();
    let mut out = vec![SUITE_WRITE_ONLY, count];
    for r in recipients {
        let st = r.wrap(&value_key)?;
        if st.kind != "age" {
            return Err(Error::Provider(format!("write-only values are sealed for age recipients, not {}", st.kind)));
        }

        let len = u32::try_from(st.body.len()).map_err(|_| Error::Provider("age file too large".into()))?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&st.body);
    }

    out.extend(encrypt(
        &value_key.0,
        &pad(novafile_value::canonical_bytes(value)),
        &aad(SUITE_WRITE_ONLY, schema, at),
    )?);
    Ok(Value::sealed(out))
}

/// The clear value of the sealed `payload` at stable path `at`.
///
/// # Errors
///
/// As [`open_value`], with no identities.
pub fn unseal_value(payload: &[u8], schema: &Schema, at: &Path, key: &DataKey) -> Result<Value, Error> {
    open_value(payload, schema, at, Some(key), &[])
}

/// The clear value of the sealed `payload` at stable path `at`: suites 1 and 2 with the
/// data `key`, suite 3 with one of `identities`.
///
/// # Errors
///
/// Returns [`Error::Decrypt`] if it does not decrypt for this place,
/// [`Error::OtherKey`] if it names another data key, [`Error::WriteOnly`] for a suite 3
/// value no identity opens, [`Error::NoKey`] without a data key for suites 1 and 2, and
/// [`Error::Format`] if the payload is malformed.
pub fn open_value(payload: &[u8], schema: &Schema, at: &Path, key: Option<&DataKey>, identities: &[&dyn Identity]) -> Result<Value, Error> {
    let fail = || Error::Decrypt(at.to_string());
    let (suite, rest) = payload.split_first().ok_or_else(|| Error::Format("empty sealed value".into()))?;
    let plain = match *suite {
        SUITE_XCHACHA20_POLY1305 => {
            let key = key.ok_or(Error::NoKey)?;
            decrypt(&key.0, rest, &aad(*suite, schema, at))?.ok_or_else(fail)?
        }
        SUITE_KEYED_PADDED => {
            let key = key.ok_or(Error::NoKey)?;
            let (id, body) = rest
                .split_first_chunk::<KEY_ID_LEN>()
                .ok_or_else(|| Error::Format("sealed payload is too short".into()))?;
            if *id != key.id_bytes() {
                return Err(Error::OtherKey {
                    path: at.to_string(),
                    found: key_id_text(id),
                    expected: key.id(),
                });
            }

            let padded = decrypt(&key.0, body, &aad(*suite, schema, at))?.ok_or_else(fail)?;
            unpad(&padded)?.to_vec()
        }
        SUITE_WRITE_ONLY => {
            let value_key = write_only_key(rest, at, identities)?;
            let body = &rest[write_only_header_len(rest)?..];
            let padded = decrypt(&value_key.0, body, &aad(*suite, schema, at))?.ok_or_else(fail)?;
            unpad(&padded)?.to_vec()
        }
        s => return Err(Error::Format(format!("unknown cipher suite {s} of a sealed value"))),
    };

    novafile_value::decode(&plain).map_err(|e| Error::Format(format!("sealed value does not decode: {e}")))
}

/// The age files of a suite 3 payload (after the suite byte).
fn write_only_files(rest: &[u8]) -> Result<Vec<&[u8]>, Error> {
    let short = || Error::Format("sealed payload is too short".into());
    let (count, mut at) = rest.split_first().ok_or_else(short)?;
    let mut files = Vec::with_capacity(usize::from(*count));
    for _ in 0..*count {
        let (len, tail) = at.split_first_chunk::<4>().ok_or_else(short)?;
        let len = usize::try_from(u32::from_be_bytes(*len)).map_err(|_| short())?;
        if tail.len() < len {
            return Err(short());
        }

        files.push(&tail[..len]);
        at = &tail[len..];
    }

    Ok(files)
}

/// Length of the count and the age files at the start of a suite 3 payload.
fn write_only_header_len(rest: &[u8]) -> Result<usize, Error> {
    Ok(1 + write_only_files(rest)?.iter().map(|f| 4 + f.len()).sum::<usize>())
}

/// The value key of a suite 3 payload, from the first age file one of `identities` opens.
fn write_only_key(rest: &[u8], at: &Path, identities: &[&dyn Identity]) -> Result<DataKey, Error> {
    for file in write_only_files(rest)? {
        let st = Stanza {
            kind: "age".into(),
            body: file.to_vec(),
            ..Stanza::default()
        };
        for i in identities {
            // Another recipient's file is no error: the next one may be ours.
            if let Ok(Some(k)) = i.unwrap(&st) {
                return Ok(k);
            }
        }
    }

    Err(Error::WriteOnly(at.to_string()))
}

/// `v` with every classified value sealed under `key`: every `@secret` value, and
/// every `@personal` one too if `personal` is set. Values already sealed are kept
/// as they are, so their ciphertexts and the document's revision only change where
/// values changed.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `v` does not conform to `schema`.
pub fn seal(v: &Value, schema: &Schema, key: &DataKey, personal: bool) -> Result<Value, Error> {
    let mut out = v.clone();
    for (path, stable) in places(v, schema, personal)? {
        let slot = novafile_patch::get_mut(&mut out, &path).map_err(|e| Error::Format(e.to_string()))?;
        // A sealed `null` would count as present for record rules (proposal 0010) until opened.
        if is_clear(slot) {
            *slot = seal_value(slot, schema, &stable, key)?;
        }
    }

    Ok(out)
}

/// `clear` sealed under `key` like [`seal`], but where `previous` (the sealed document
/// that `clear` was unsealed from and then edited) holds a ciphertext for the same
/// place and the same clear value, that ciphertext is kept. Editing one secret then
/// changes one line of the file, not every sealed value.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if either document does not conform to `schema`, and
/// [`Error::Decrypt`] if a ciphertext of `previous` does not decrypt under `key`.
pub fn reseal(previous: &Value, clear: &Value, schema: &Schema, key: &DataKey, personal: bool) -> Result<Value, Error> {
    let mut old: Vec<(Path, &[u8])> = Vec::new();
    for (path, stable, _) in marks(previous, schema)? {
        // A write-only value is never kept: a writer with the data key replaces it.
        if let Some(ct) = path.get(previous).ok().and_then(Value::as_sealed)
            && payload_suite(ct) != Some(SUITE_WRITE_ONLY)
        {
            old.push((stable, ct));
        }
    }

    let mut out = clear.clone();
    for (path, stable) in places(clear, schema, personal)? {
        let slot = novafile_patch::get_mut(&mut out, &path).map_err(|e| Error::Format(e.to_string()))?;
        if !is_clear(slot) {
            continue;
        }

        // Unkeyed elements share a stable path (`[*]`), so every candidate is tried;
        // a kept ciphertext is used up, so two equal values never share one.
        let mut kept = None;
        for (i, (p, ct)) in old.iter().enumerate() {
            if *p == stable && unseal_value(ct, schema, &stable, key)? == *slot {
                kept = Some(i);
                break;
            }
        }

        *slot = match kept {
            Some(i) => Value::sealed(old.swap_remove(i).1.to_vec()),
            None => seal_value(slot, schema, &stable, key)?,
        };
    }

    Ok(out)
}

/// Whether `v` holds a sealed `@personal` value, so that a reseal seals personal values too.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `v` does not conform to `schema`.
pub fn seals_personal(v: &Value, schema: &Schema) -> Result<bool, Error> {
    Ok(marks(v, schema)?
        .iter()
        .any(|(p, _, c)| *c == Class::Personal && p.get(v).is_ok_and(|x| x.as_sealed().is_some())))
}

/// `v` with every sealed value decrypted under `key`. The result is checked
/// against `schema`, so a sealed value whose clear value does not fit its type is
/// an error like any other invalid value.
///
/// # Errors
///
/// Returns [`Error::Decrypt`] for a value that does not decrypt, [`Error::Unplaced`]
/// for a sealed value in a place without its own class, and [`Error::Invalid`] if
/// `v` or the unsealed result does not conform to `schema`; [`Error::Clear`] if a
/// value sealing would seal is in clear, which in a sealed document means someone
/// without the key may have written it.
pub fn unseal(v: &Value, schema: &Schema, key: &DataKey) -> Result<Value, Error> {
    unseal_with(v, schema, Some(key), &[])
}

/// As [`unseal`], opening write-only values (suite 3) with `identities`; without a data
/// key, only those.
///
/// # Errors
///
/// As [`unseal`], and as [`open_value`].
pub fn unseal_with(v: &Value, schema: &Schema, key: Option<&DataKey>, identities: &[&dyn Identity]) -> Result<Value, Error> {
    let personal = seals_personal(v, schema)?;
    let clear = clear_places(v, schema, personal)?;
    if !clear.is_empty() {
        return Err(Error::Clear(clear.iter().map(ToString::to_string).collect()));
    }

    unseal_allowing_clear_with(v, schema, key, identities)
}

/// As [`unseal`], but clear values where sealing would seal them pass: for tools that
/// seal the result again, such as an editor of the clear document.
///
/// # Errors
///
/// As [`unseal`], without [`Error::Clear`].
pub fn unseal_allowing_clear(v: &Value, schema: &Schema, key: &DataKey) -> Result<Value, Error> {
    unseal_allowing_clear_with(v, schema, Some(key), &[])
}

/// As [`unseal_allowing_clear`], opening write-only values with `identities`.
///
/// # Errors
///
/// As [`unseal_with`], without [`Error::Clear`].
pub fn unseal_allowing_clear_with(v: &Value, schema: &Schema, key: Option<&DataKey>, identities: &[&dyn Identity]) -> Result<Value, Error> {
    let mut out = v.clone();
    let mut opened: Vec<Path> = Vec::new();
    // Each round opens the sealed values that classification reaches; one sealed inside
    // another is reached in the next round.
    while out.contains_sealed() {
        let before = opened.len();
        for (path, stable, _) in marks(&out, schema)? {
            if let Ok(slot) = novafile_patch::get_mut(&mut out, &path)
                && let Some(payload) = slot.as_sealed()
            {
                *slot = open_value(payload, schema, &stable, key, identities)?;
                opened.push(path);
            }
        }

        if opened.len() == before {
            return Err(Error::Unplaced(String::new()));
        }
    }

    // Every opened value must still be classified: under `string @secret | int`, a
    // sealed value is accepted by the classified member but could hold an `int`.
    schema.validate(&out).map_err(Error::Invalid)?;
    let classified = schema.classify_source(&out).map_err(Error::Invalid)?;
    if let Some(p) = opened.iter().find(|p| !classified.iter().any(|(q, _)| p.0.starts_with(&q.0))) {
        return Err(Error::Unplaced(p.to_string()));
    }

    Ok(out)
}

/// Whether the line `l` is a header directive: `@name` followed by a space or the end
/// of the line. `@set[` and `@map{` open a body instead.
fn is_directive_line(l: &str) -> bool {
    let Some(rest) = l.strip_prefix('@') else { return false };
    let name_len = rest.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_').count();
    name_len > 0 && rest[name_len..].chars().next().is_none_or(char::is_whitespace)
}

/// `src` with its `@seal` lines replaced by `stanzas`, placed after `@nova` and
/// `@schema`. Only the header is touched, never the body; render the new value
/// into the result with [`novafile_text::render_preserving`].
#[must_use]
pub fn with_seal_lines(src: &str, stanzas: &[Stanza]) -> String {
    let lines: Vec<&str> = src.split_inclusive('\n').collect();
    let header = lines
        .iter()
        .take_while(|l| {
            let t = l.trim_end();
            t.is_empty() || t.starts_with('#') || is_directive_line(t)
        })
        .count();
    let is_seal = |l: &str| l.trim_end() == "@seal" || l.starts_with("@seal ");
    let mut head: Vec<String> = lines[..header].iter().filter(|l| !is_seal(l)).map(|l| (*l).to_owned()).collect();
    let at = head
        .iter()
        .rposition(|l| l.starts_with("@nova") || l.starts_with("@schema"))
        .map_or(0, |i| i + 1);
    if at > 0 && !head[at - 1].ends_with('\n') {
        head[at - 1].push('\n');
    }

    // Sealed values are NOVA 0.2: a document declaring 0.1 now declares 0.2.
    if !stanzas.is_empty()
        && let Some(l) = head.iter_mut().find(|l| l.trim_end() == "@nova 0.1")
    {
        *l = l.replacen("0.1", "0.2", 1);
    }

    let seals = stanzas.iter().map(|s| format!("@seal {}\n", s.to_arg()));
    head.splice(at..at, seals);
    head.concat() + &lines[header..].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `@seal` lines go after `@schema`, replace the old ones, and body lines are never touched.
    #[test]
    fn seal_lines_replace_only_the_header() {
        let st = Stanza {
            kind: "age".into(),
            body: vec![1, 2, 3],
            label: "age1x".into(),
            ..Stanza::default()
        };
        let src = "# config\n@schema a.b/c@1.0.0\n@seal age AAAA age1old\nnote: |\n  @seal age keep\n";
        let out = with_seal_lines(src, std::slice::from_ref(&st));
        assert_eq!(out, "# config\n@schema a.b/c@1.0.0\n@seal age AQID age1x\nnote: |\n  @seal age keep\n");
        assert_eq!(with_seal_lines("x: 1\n", &[]), "x: 1\n");
        assert_eq!(with_seal_lines("x: 1\n", std::slice::from_ref(&st)), "@seal age AQID age1x\nx: 1\n");
        assert!(!is_directive_line("@set[1]") && is_directive_line("@schema x"));
        let upgraded = with_seal_lines("@nova 0.1\n@schema a.b/c@1.0.0\nx: 1\n", std::slice::from_ref(&st));
        assert!(upgraded.starts_with("@nova 0.2\n@schema a.b/c@1.0.0\n@seal age AQID age1x\n"), "{upgraded}");
    }
}
