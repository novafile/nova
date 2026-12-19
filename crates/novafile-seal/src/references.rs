//! `@file` and `@env` references (proposal 0013): values a loader fetches from
//! outside the document, such as secrets a container platform mounts or injects.

use crate::{Error, Identity, input_value, stanzas, unseal_with, unwrap_key};
use novafile_schema::Schema;
use novafile_text::ast::Directive;
use novafile_text::{Path, Segment};
use novafile_value::{Reference, Value};

/// Environment variables that hold nova's own keys: a reference to one would put a key
/// into the configuration, where an unclassified field is never redacted.
const OWN_KEYS: [&str; 5] = [
    "NOVA_IDENTITY",
    "NOVA_PASSPHRASE",
    "NOVA_PASSPHRASE_FILE",
    "NOVA_PASSPHRASE_PATH",
    "NOVA_REDACT_KEY",
];

/// The largest file an `@file` reference reads.
const MAX_FILE: u64 = 1 << 20;

/// Where a loader finds what a document refers to, and the keys of its sealed values.
/// Nothing is fetched unless it is named here.
#[derive(Default)]
pub struct Sources<'a> {
    /// Identities that may unwrap the data key of sealed values.
    pub identities: &'a [&'a dyn Identity],
    /// The directory `@file` paths are relative to, such as a mounted secret
    /// (`/var/run/secrets/app`). Without one, `@file` references fail.
    pub secrets_dir: Option<&'a std::path::Path>,
    /// Whether `@env` references read the process environment.
    pub environment: bool,
}

impl Sources<'_> {
    /// The stored value `v` of a document with `directives`, with its sealed values
    /// opened and its references fetched, ready for resolution against `schema`.
    ///
    /// # Errors
    ///
    /// As [`unseal_with`] and [`resolve_references`].
    pub fn open(&self, directives: &[Directive], v: Value, schema: &Schema) -> Result<Value, Error> {
        let st = stanzas(directives)?;
        // With @seal lines and nothing sealed, someone may have replaced every secret: unseal checks.
        let v = if st.is_empty() && !v.contains_sealed() {
            v
        } else {
            // The identities also open write-only values (proposal 0012.4.4).
            unseal_with(&v, schema, Some(&unwrap_key(&st, self.identities)?), self.identities)?
        };

        resolve_references(&v, Some(schema), &mut |r| self.fetch(r))
    }

    /// The text `r` refers to, from the secrets directory or the environment.
    ///
    /// # Errors
    ///
    /// Why it cannot be fetched; never the content.
    pub fn fetch(&self, r: Reference<'_>) -> Result<String, String> {
        match r {
            Reference::Env(name) => {
                if !self.environment {
                    return Err("the loader does not read the environment".into());
                }

                std::env::var(name).map_err(|e| match e {
                    std::env::VarError::NotPresent => "is not set".to_owned(),
                    std::env::VarError::NotUnicode(_) => "is not UTF-8".to_owned(),
                })
            }
            Reference::File(rel) => {
                let root = self.secrets_dir.ok_or("the loader has no secrets directory")?;
                read_under(root, rel)
            }
        }
    }
}

/// The text of the file `rel` under `root`. Both are resolved through symlinks and the
/// file must stay inside `root`: Kubernetes links a mounted secret's keys through
/// `..data` inside the mount, which passes; a link out of it does not.
fn read_under(root: &std::path::Path, rel: &str) -> Result<String, String> {
    use std::io::Read as _;
    let root = root
        .canonicalize()
        .map_err(|e| format!("the secrets directory cannot be opened ({})", e.kind()))?;
    let file = root.join(rel).canonicalize().map_err(|e| format!("cannot be opened ({})", e.kind()))?;
    if !file.starts_with(&root) {
        return Err("leads out of the secrets directory".into());
    }

    let f = std::fs::File::open(&file).map_err(|e| format!("cannot be opened ({})", e.kind()))?;
    let mut text = String::new();
    let read = f
        .take(MAX_FILE + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot be read ({})", e.kind()))?;
    if read as u64 > MAX_FILE {
        return Err(format!("is larger than {MAX_FILE} bytes"));
    }

    Ok(text)
}

/// `text` without one trailing line feed (and a carriage return before it): files,
/// secret stores and editors usually add one.
#[must_use]
pub fn without_newline(text: &str) -> &str {
    text.strip_suffix('\n').map_or(text, |t| t.strip_suffix('\r').unwrap_or(t))
}

/// The references in `v`, in document order, each once.
#[must_use]
pub fn references(v: &Value) -> Vec<Reference<'_>> {
    fn visit<'a>(v: &'a Value, out: &mut Vec<Reference<'a>>) {
        if let Some(r) = v.as_reference() {
            if !out.contains(&r) {
                out.push(r);
            }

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

/// `v` with every `@file` and `@env` reference replaced by what `fetch` returns for it.
/// One trailing newline is dropped, as files and secret stores usually add one. With a
/// schema, the text becomes a value of the type at its place ([`input_value`]): `8080`
/// is an int for a `u16`, and stays text for a `string`. Without one, it is a string.
///
/// # Errors
///
/// Returns [`Error::Reference`] naming the reference, never the fetched content: a
/// reference to one of nova's own keys, one in a map key or set element, one that
/// cannot be fetched, or text that is not a value of its type.
pub fn resolve_references(v: &Value, schema: Option<&Schema>, fetch: &mut dyn FnMut(Reference<'_>) -> Result<String, String>) -> Result<Value, Error> {
    let mut out = v.clone();
    if !out.contains_references() {
        return Ok(out);
    }

    // The stored document must conform before anything is fetched: afterwards a fetched
    // value no longer shows that it came from a file, and a document that fails later
    // would have read secrets for nothing (or shown them unclassified).
    if let Some(s) = schema {
        s.validate(v).map_err(Error::Invalid)?;
    }

    walk(&mut out, &mut Vec::new(), schema, fetch)?;
    // And after: a fetched value that does not fit its type would leave a document whose
    // values cannot be classified, with the fetched secrets in it.
    if let Some(s) = schema {
        s.validate(&out).map_err(Error::Invalid)?;
    }

    Ok(out)
}

/// [`resolve_references`] below `at`.
fn walk(v: &mut Value, at: &mut Vec<Segment>, schema: Option<&Schema>, fetch: &mut dyn FnMut(Reference<'_>) -> Result<String, String>) -> Result<(), Error> {
    if let Some(r) = v.as_reference() {
        let path = Path(at.clone());
        let fail = |why: String| Error::Reference(format!("{} at {path}: {why}", r.to_text()));
        r.check().map_err(&fail)?;
        if let Reference::Env(name) = r
            && OWN_KEYS.contains(&name)
        {
            return Err(fail("names one of nova's own keys, which must not become configuration".into()));
        }

        let fetched = fetch(r).map_err(fail)?;
        let text = without_newline(&fetched).to_owned();

        let got = match schema {
            Some(s) => input_value(s, &path, &text),
            None => Value::String(text),
        };
        // Fetched text is a value, never another reference or a sealed value.
        if got.contains_references() || got.contains_sealed() {
            return Err(fail("fetched text that is itself a reference or a sealed value".into()));
        }

        *v = got;
        return Ok(());
    }

    match v {
        Value::Record(r) => {
            for (k, x) in r.iter_mut() {
                at.push(Segment::Field(k.clone()));
                walk(x, at, schema, fetch)?;
                at.pop();
            }
        }
        Value::List(items) | Value::Tuple(items) => {
            for (i, x) in items.iter_mut().enumerate() {
                at.push(Segment::Index(i64::try_from(i).unwrap_or(i64::MAX)));
                walk(x, at, schema, fetch)?;
                at.pop();
            }
        }
        Value::Map(entries) => {
            for (k, x) in entries.iter_mut() {
                if k.contains_references() {
                    return Err(Error::Reference(format!("a map key at {} is a reference", Path(at.clone()))));
                }

                at.push(Segment::Key(k.clone()));
                walk(x, at, schema, fetch)?;
                at.pop();
            }
        }
        Value::Set(items) if items.iter().any(Value::contains_references) => {
            return Err(Error::Reference(format!("a set element at {} is a reference", Path(at.clone()))));
        }
        // A variant's payload has no path of its own: its text stays a string.
        Value::Variant(_, Some(p)) => walk(p, at, None, fetch)?,
        _ => {}
    }

    Ok(())
}
