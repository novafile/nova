//! Sealed values on the command line (proposal 0012): `nvf seal`, `nvf unseal`,
//! `nvf secret set`, `nvf edit`, and unsealing for `--reveal` and `nvf patch`.

use crate::{Loaded, R, lookup, read_text, start_of, write_atomic};
use novafile_schema::Schema;
use novafile_seal::{AgeIdentity, AgeRecipient, DataKey, Document, Identity, PassphraseKey, Recipient, Stanza};
use novafile_text::Profile;
use novafile_value::Value;
use std::path::{Path, PathBuf};

/// The environment variable naming the identity: an `AGE-SECRET-KEY-1…` key, or the
/// path of an age identity file.
const IDENTITY_ENV: &str = "NOVA_IDENTITY";

/// The environment variable holding the passphrase of `@seal argon2id(…)` lines.
const PASSPHRASE_ENV: &str = "NOVA_PASSPHRASE";

/// The passphrase from `NOVA_PASSPHRASE`. Agents get it too: the environment is the
/// host's to configure, as with `NOVA_IDENTITY`.
fn passphrase() -> R<Option<PassphraseKey>> {
    let Some(v) = std::env::var_os(PASSPHRASE_ENV).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let v = v.to_str().ok_or(format!("{PASSPHRASE_ENV} is not UTF-8"))?;
    PassphraseKey::new(v).map(Some).map_err(|e| e.to_string().into())
}

/// The user's age identities: `NOVA_IDENTITY`, else `nova/identities` in the user's
/// configuration directory. Agents only get one the host configured through the
/// environment, so an agent cannot unseal with a key it found on disk.
fn identity(agent: bool) -> R<Option<AgeIdentity>> {
    if let Some(v) = std::env::var_os(IDENTITY_ENV).filter(|v| !v.is_empty()) {
        let v = v.to_str().ok_or(format!("{IDENTITY_ENV} is not UTF-8"))?;
        let text = if v.trim_start().starts_with("AGE-SECRET-KEY-") {
            v.to_owned()
        } else {
            read_text(Path::new(v))?
        };
        return AgeIdentity::parse(&text).map(Some).map_err(|e| format!("{IDENTITY_ENV}: {e}").into());
    }

    if agent {
        return Ok(None);
    }

    let Some(path) = novafile_schema::catalog::config_dir().map(|d| d.join("nova").join("identities")) else {
        return Ok(None);
    };

    if !path.is_file() {
        return Ok(None);
    }

    AgeIdentity::parse(&read_text(&path)?)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()).into())
}

/// The schema a sealed document names with `@schema`; sealing needs one, since the
/// schema decides what is classified.
fn schema_of(directives: &[(String, String)], file: &Path) -> R<Schema> {
    let reference = directives
        .iter()
        .find(|(n, a)| n == "schema" && !a.is_empty())
        .map(|(_, a)| a.as_str())
        .ok_or_else(|| {
            format!(
                "{}: sealing needs a @schema line, since the schema decides which values are classified",
                file.display()
            )
        })?;
    Ok(lookup(reference, &[], start_of(file), false)?.0)
}

/// The stanzas of the `@seal` lines.
fn stanzas_of(directives: &[(String, String)]) -> R<Vec<Stanza>> {
    directives
        .iter()
        .filter(|(n, _)| n == novafile_seal::SEAL_DIRECTIVE)
        .map(|(_, a)| Stanza::parse(a).map_err(|e| e.to_string().into()))
        .collect()
}

/// The data key of a document with `stanzas`, unwrapped with the user's identity.
fn data_key(stanzas: &[Stanza], file: &Path, agent: bool) -> R<DataKey> {
    let age = identity(agent)?;
    let pass = passphrase()?;
    let mut ids: Vec<&dyn Identity> = Vec::new();
    ids.extend(age.as_ref().map(|i| i as &dyn Identity));
    ids.extend(pass.as_ref().map(|p| p as &dyn Identity));
    if ids.is_empty() {
        return Err(if agent {
            // No directions: they would tell an agent where a key could be found.
            format!("{}: the document is sealed, and agents do not unseal it", file.display())
        } else {
            format!(
                "{}: the document is sealed; set {IDENTITY_ENV} to an age identity (or put one in ~/.config/nova/identities), or {PASSPHRASE_ENV} for a passphrase",
                file.display()
            )
        }
        .into());
    }

    novafile_seal::unwrap_key(stanzas, &ids).map_err(|e| format!("{}: {e}", file.display()).into())
}

/// A text document opened for sealing, with the schema its `@schema` line names.
struct Opened {
    /// The document: source, stored value and `@seal` lines.
    doc: Document,
    /// Its `@schema`.
    schema: Schema,
}

impl std::ops::Deref for Opened {
    type Target = Document;

    fn deref(&self) -> &Document {
        &self.doc
    }
}

/// Opens the NOVA text document `file`.
fn open(file: &Path) -> R<Opened> {
    let src = read_text(file)?;
    let doc = Document::parse(&src).map_err(|e| format!("{}: {e}", file.display()))?;
    let directives: Vec<(String, String)> = novafile_text::parse_document(&src)
        .map_err(|e| format!("{}: {e}", file.display()))?
        .directives
        .iter()
        .map(|d| (d.name.clone(), d.arg.clone()))
        .collect();
    Ok(Opened {
        schema: schema_of(&directives, file)?,
        doc,
    })
}

/// `src` rendered with `value` and `stanzas`, keeping comments and layout.
fn render(src: &str, value: &Value, stanzas: &[Stanza], file: &Path) -> R<String> {
    novafile_text::render_preserving(&novafile_seal::with_seal_lines(src, stanzas), value, Profile::Human)
        .map_err(|e| format!("{}: {e}", file.display()).into())
}

/// Paths of classified values that are stored in clear.
fn clear_places(v: &Value, schema: &Schema, personal: bool) -> R<Vec<String>> {
    let places = novafile_seal::clear_places(v, schema, personal).map_err(|e| e.to_string())?;
    Ok(places.iter().map(ToString::to_string).collect())
}

/// Recipients from `--recipient` values, or else the identity's own; with
/// `passphrase`, the passphrase of `NOVA_PASSPHRASE` too (and then no age recipient
/// is needed).
fn recipients(given: &[String], passphrase: bool, agent: bool) -> R<Vec<Box<dyn Recipient>>> {
    let mut out: Vec<Box<dyn Recipient>> = Vec::new();
    if passphrase {
        let pass = self::passphrase()?.ok_or(format!("--passphrase needs {PASSPHRASE_ENV}"))?;
        out.push(Box::new(pass));
    }

    if !given.is_empty() {
        for r in given {
            out.push(Box::new(r.parse::<AgeRecipient>().map_err(|e| e.to_string())?));
        }
    } else if let Some(id) = identity(agent)? {
        out.extend(id.recipients().into_iter().map(|r| Box::new(r) as Box<dyn Recipient>));
    } else if out.is_empty() {
        return Err(format!(
            "no recipient: pass --recipient age1…, or set {IDENTITY_ENV} (or ~/.config/nova/identities) to seal for your own key (`nvf keygen` makes one), or --passphrase with {PASSPHRASE_ENV}"
        )
        .into());
    }

    Ok(out)
}

/// `key` wrapped for `rs`.
fn wrap(key: &DataKey, rs: &[Box<dyn Recipient>]) -> R<Vec<Stanza>> {
    let rs: Vec<&dyn Recipient> = rs.iter().map(AsRef::as_ref).collect();
    novafile_seal::wrap_key(key, &rs).map_err(|e| e.to_string().into())
}

/// Whether nvf can wrap a new key for this stanza's kind: age, or a passphrase.
fn rewrappable(s: &Stanza) -> bool {
    s.kind == novafile_seal::AGE_KIND || s.kind == novafile_seal::ARGON2ID_KIND
}

/// The switches of `nvf seal`.
#[derive(Clone, Copy)]
pub(crate) struct SealFlags {
    /// Wrap the key under `NOVA_PASSPHRASE` too.
    pub(crate) passphrase: bool,
    /// Seal `@personal` values too.
    pub(crate) personal: bool,
    /// Re-encrypt under a new data key.
    pub(crate) rotate: bool,
}

/// `nvf seal`: seal every classified value in place.
pub(crate) fn seal(file: &Path, given: &[String], flags: SealFlags, agent: bool) -> R<()> {
    let SealFlags { passphrase, personal, rotate } = flags;
    let _lock = crate::lock(file)?;
    let o = open(file)?;
    let clear = clear_places(&o.value, &o.schema, personal)?;
    let (value, stanzas) = if o.stanzas.is_empty() || rotate {
        let clear_value = if o.stanzas.is_empty() {
            o.value.clone()
        } else {
            let old = data_key(&o.stanzas, file, agent)?;
            novafile_seal::unseal(&o.value, &o.schema, &old).map_err(|e| e.to_string())?
        };

        // A rotation keeps the age recipients and the passphrase the header names, unless
        // others are given; a stanza of another kind cannot be wrapped again here, and
        // dropping it would lock its key service out.
        if rotate && given.is_empty() && !o.stanzas.iter().all(rewrappable) {
            return Err(format!(
                "{}: a @seal line is not for age or a passphrase, and nvf cannot wrap a new key for it; pass the recipients with --recipient",
                file.display()
            )
            .into());
        }

        let labels: Vec<String> = o
            .stanzas
            .iter()
            .filter(|s| s.kind == novafile_seal::AGE_KIND)
            .map(|s| s.label.clone())
            .collect();
        let keep_pass = rotate && given.is_empty() && o.stanzas.iter().any(|s| s.kind == novafile_seal::ARGON2ID_KIND);
        let rs = if rotate && given.is_empty() && labels.is_empty() {
            recipients(&[], true, agent)?
        } else {
            recipients(if rotate && given.is_empty() { &labels } else { given }, passphrase || keep_pass, agent)?
        };
        let key = DataKey::generate();
        let personal = personal || novafile_seal::seals_personal(&o.value, &o.schema).map_err(|e| e.to_string())?;
        let v = novafile_seal::seal(&clear_value, &o.schema, &key, personal).map_err(|e| e.to_string())?;
        (v, wrap(&key, &rs)?)
    } else {
        let key = data_key(&o.stanzas, file, agent)?;
        let v = novafile_seal::seal(&o.value, &o.schema, &key, personal).map_err(|e| e.to_string())?;
        let mut stanzas = o.stanzas.clone();
        let new_pass = passphrase && !stanzas.iter().any(|s| s.kind == novafile_seal::ARGON2ID_KIND);
        if !given.is_empty() {
            stanzas.extend(wrap(&key, &recipients(given, new_pass, agent)?)?);
        } else if new_pass {
            let pass = self::passphrase()?.ok_or(format!("--passphrase needs {PASSPHRASE_ENV}"))?;
            stanzas.extend(wrap(&key, &[Box::new(pass) as Box<dyn Recipient>])?);
        }

        (v, stanzas)
    };

    write_atomic(file, render(&o.src, &value, &stanzas, file)?.as_bytes())?;
    if !clear.is_empty() {
        eprintln!(
            "sealed {} value(s): {}\nwarning: their clear values remain in version control history and backups; rotate those secrets",
            clear.len(),
            clear.join(", ")
        );
    }

    Ok(())
}

/// `nvf keygen`: write a new age identity and print its recipient. Refused for agents,
/// which must not hold keys the user did not give them.
pub(crate) fn keygen(output: Option<&Path>, agent: bool) -> R<()> {
    if agent {
        return Err("agents do not make identities; ask the user to run `nvf keygen`".into());
    }

    let (text, recipient) = AgeIdentity::generate();
    if output == Some(Path::new("-")) {
        print!("{text}");
    } else {
        let path = match output {
            Some(p) => p.to_path_buf(),
            None => novafile_schema::catalog::config_dir()
                .map(|d| d.join("nova").join("identities"))
                .ok_or("no configuration directory; pass -o FILE")?,
        };

        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }

        crate::write_new_private(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!("wrote {}", path.display());
    }

    eprintln!("public key (pass it to `nvf seal --recipient`):");
    println!("{recipient}");
    Ok(())
}

/// `nvf unseal`: print the document with every value in clear, never in place.
pub(crate) fn unseal(file: &Path, output: Option<&Path>, agent: bool) -> R<()> {
    if output.is_some_and(|o| same_file(o, file)) {
        return Err("nvf unseal never writes the clear document over the sealed one; choose another -o path outside the project".into());
    }

    let o = open(file)?;
    let key = data_key(&o.stanzas, file, agent)?;
    let clear = novafile_seal::unseal(&o.value, &o.schema, &key).map_err(|e| e.to_string())?;
    let text = render(&o.src, &clear, &[], file)?;
    crate::out(text.as_bytes(), output)
}

/// Whether `a` and `b` name the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// The key of `o`, or a new key wrapped for the identity's recipients if `o` is not sealed yet.
fn key_or_new(o: &Opened, file: &Path, agent: bool) -> R<(DataKey, Vec<Stanza>)> {
    if o.stanzas.is_empty() {
        let key = DataKey::generate();
        let st = wrap(&key, &recipients(&[], false, agent)?)?;
        Ok((key, st))
    } else {
        Ok((data_key(&o.stanzas, file, agent)?, o.stanzas.clone()))
    }
}

/// `clear` (the edited clear document) sealed again, keeping the ciphertexts of unchanged values.
fn resealed(o: &Opened, clear: &Value, key: &DataKey) -> R<Value> {
    Ok(o.doc.reseal(&o.schema, clear, key).map_err(|e| match e {
        novafile_seal::Error::Invalid(i) => crate::issues(&i),
        e => e.to_string(),
    })?)
}

/// `nvf secret set`: set one classified value from stdin, sealed, without a clear file.
pub(crate) fn secret_set(file: &Path, path: &str, typed: bool, agent: bool) -> R<()> {
    let _lock = crate::lock(file)?;
    let o = open(file)?;
    let at = novafile_text::Path::parse(path)?;
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input).map_err(|e| format!("stdin: {e}"))?;
    let input = input.strip_suffix('\n').map_or(input.as_str(), |s| s.strip_suffix('\r').unwrap_or(s));
    let new = if typed {
        // The message would show the value.
        novafile_text::parse_flow(input).map_err(|_| "stdin is not a NOVA flow value")?
    } else {
        Value::String(input.to_owned())
    };

    let (key, stanzas) = key_or_new(&o, file, agent)?;
    // Issue messages about classified values never show them.
    let v = o.doc.set(&o.schema, &key, &at, new).map_err(|e| match e {
        novafile_seal::Error::Invalid(i) => crate::issues(&i),
        e @ novafile_seal::Error::Unclassified(_) => format!("{e}; use nvf patch"),
        e => e.to_string(),
    })?;

    write_atomic(file, render(&o.src, &v, &stanzas, file)?.as_bytes())
}

/// `nvf edit`: edit the clear document in `$EDITOR`, from a private temporary file
/// outside the project, and seal it again. The editor runs through `sh`, so only on Unix.
pub(crate) fn edit(file: &Path, agent: bool) -> R<()> {
    if cfg!(not(unix)) {
        return Err("nvf edit needs a Unix shell to run the editor; use `nvf secret set`".into());
    }

    if agent {
        return Err("nvf edit opens an editor on clear values; agents use `nvf secret set` instead".into());
    }

    let _lock = crate::lock(file)?;
    let o = open(file)?;
    let (key, stanzas) = key_or_new(&o, file, agent)?;
    let clear = novafile_seal::unseal(&o.value, &o.schema, &key).map_err(|e| e.to_string())?;
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    if inside_project(&dir, file) {
        return Err(format!(
            "{}: the temporary directory is inside the project, where clear values could be read or committed; set XDG_RUNTIME_DIR or TMPDIR elsewhere",
            dir.display()
        )
        .into());
    }

    let tmp = dir.join(format!(
        "nvf-edit-{}-{}.nova",
        std::process::id(),
        file.file_stem().and_then(|s| s.to_str()).unwrap_or("doc")
    ));
    crate::write_new_private(&tmp, render(&o.src, &clear, &[], file)?.as_bytes()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let result = (|| -> R<()> {
        let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{editor} \"$1\""))
            .arg("sh")
            .arg(&tmp)
            .status()
            .map_err(|e| format!("{editor}: {e}"))?;
        if !status.success() {
            return Err(format!("{editor} failed; {} is unchanged", file.display()).into());
        }

        let edited_src = read_text(&tmp)?;
        let edited = novafile_text::parse_document(&edited_src)
            .map_err(|e| e.to_string())?
            .value()
            .map_err(|e| e.to_string())?;
        o.schema.validate(&edited).map_err(|i| crate::issues(&i))?;
        // Comments and layout come from the edited text, the `@seal` lines from the file.
        let v = resealed(&o, &edited, &key)?;
        write_atomic(file, render(&edited_src, &v, &stanzas, file)?.as_bytes())
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Whether `dir` lies inside the project of `file`: the nearest ancestor of `file`
/// with a `.git`, else the directory of `file`.
fn inside_project(dir: &Path, file: &Path) -> bool {
    let (Ok(dir), Ok(file)) = (dir.canonicalize(), file.canonicalize()) else {
        return false;
    };

    let parent = file.parent().unwrap_or(&file);
    let root = parent.ancestors().find(|a| a.join(".git").exists()).unwrap_or(parent);
    dir.starts_with(root)
}

/// `l` with its sealed values in clear, for `--reveal`; `l` itself, with a warning, if
/// there is no key to unseal with.
pub(crate) fn revealed(l: &Loaded, file: &Path, schema: Option<&Schema>, agent: bool) -> R<Option<Loaded>> {
    if !l.value.contains_sealed() {
        return Ok(None);
    }

    let found;
    let s = if let Some(s) = schema {
        s
    } else {
        found = schema_of(&l.directives, file)?;
        &found
    };

    let stanzas = stanzas_of(&l.directives)?;
    let key = match data_key(&stanzas, file, agent) {
        Ok(k) => k,
        Err(e) if agent => return Err(e),
        Err(e) => {
            eprintln!("warning: sealed values stay sealed: {}", e.0);
            return Ok(None);
        }
    };

    let value = novafile_seal::unseal(&l.value, s, &key).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Some(Loaded {
        directives: l.directives.iter().filter(|(n, _)| n != novafile_seal::SEAL_DIRECTIVE).cloned().collect(),
        value,
    }))
}

/// After `nvf patch` on a sealed document: `patched` with every classified value it
/// wrote in clear sealed under the document's key, so a patch never stores a secret in clear.
pub(crate) fn seal_patched(src: &str, previous: &Value, patched: &Value, file: &Path, agent: bool) -> R<Option<String>> {
    let doc = novafile_text::parse_document(src).map_err(|e| e.to_string())?;
    let directives: Vec<(String, String)> = doc.directives.iter().map(|d| (d.name.clone(), d.arg.clone())).collect();
    let stanzas = stanzas_of(&directives)?;
    if stanzas.is_empty() {
        return Ok(None);
    }

    let schema = schema_of(&directives, file)?;
    let personal = novafile_seal::seals_personal(previous, &schema).map_err(|e| e.to_string())?;
    if clear_places(patched, &schema, personal)?.is_empty() {
        return Ok(None);
    }

    let key = data_key(&stanzas, file, agent)?;
    let v = novafile_seal::reseal(previous, patched, &schema, &key, personal).map_err(|e| e.to_string())?;
    Ok(Some(render(src, &v, &stanzas, file)?))
}
