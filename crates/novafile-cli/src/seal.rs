//! Sealed values on the command line (proposal 0012): `nvf seal`, `nvf unseal`,
//! `nvf secret set`, `nvf edit`, and unsealing for `--reveal` and `nvf patch`.

use crate::{Loaded, R, lookup, read_text, start_of, write_atomic};
use novafile_schema::Schema;
use novafile_seal::{AgeIdentity, AgeRecipient, DataKey, Document, Identity, PassphraseKey, Recipient, Stanza};
use novafile_text::Profile;
use novafile_value::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The coding agent detected while agent mode was turned off (`--agent off`): it may be
/// the agent that turned it off, so reading the user's key asks the user first.
pub(crate) static AGENT_OFF_BY: OnceLock<String> = OnceLock::new();

/// The environment variable naming the identity: an `AGE-SECRET-KEY-PQ-1…` or `AGE-SECRET-KEY-1…` key, or the
/// path of an age identity file.
const IDENTITY_ENV: &str = "NOVA_IDENTITY";

/// The environment variable holding the passphrase of `@seal argon2id(…)` lines.
const PASSPHRASE_ENV: &str = "NOVA_PASSPHRASE";

/// The environment variables naming a file that holds the passphrase, as container
/// platforms mount secrets; `_PATH` is another name for `_FILE`.
const PASSPHRASE_FILE_ENVS: [&str; 2] = ["NOVA_PASSPHRASE_FILE", "NOVA_PASSPHRASE_PATH"];

/// How messages name the ways to give the passphrase.
const PASSPHRASE_HINT: &str = "NOVA_PASSPHRASE (or NOVA_PASSPHRASE_FILE)";

/// The passphrase from `NOVA_PASSPHRASE`, or from the file `NOVA_PASSPHRASE_FILE` (or
/// `NOVA_PASSPHRASE_PATH`) names, without one trailing newline. Agents get it too: the
/// environment is the host's to configure, as with `NOVA_IDENTITY`.
fn passphrase() -> R<Option<PassphraseKey>> {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(|v| (k.to_owned(), v));
    let given: Vec<(String, std::ffi::OsString)> = std::iter::once(PASSPHRASE_ENV).chain(PASSPHRASE_FILE_ENVS).filter_map(set).collect();
    let Some((name, v)) = given.first() else {
        return Ok(None);
    };

    if given.len() > 1 {
        let names: Vec<&str> = given.iter().map(|(k, _)| k.as_str()).collect();
        return Err(format!("{} are all set; set only one", names.join(" and ")).into());
    }

    let text = if name == PASSPHRASE_ENV {
        v.to_str().ok_or(format!("{PASSPHRASE_ENV} is not UTF-8"))?.to_owned()
    } else {
        // Never repeat the content in a message: it is the passphrase.
        let t = std::fs::read_to_string(v).map_err(|e| format!("{name}: cannot read the file it names ({})", e.kind()))?;
        novafile_seal::without_newline(&t).to_owned()
    };

    PassphraseKey::new(&text).map(Some).map_err(|e| e.to_string().into())
}

/// The user's age identities: `NOVA_IDENTITY`, else `nova/identities` in the user's
/// configuration directory. Agents only get one the host configured through the
/// environment, so an agent cannot unseal with a key it found on disk.
fn identity(agent: bool) -> R<Option<AgeIdentity>> {
    if let Some(v) = std::env::var_os(IDENTITY_ENV).filter(|v| !v.is_empty()) {
        // Never repeat the value in a message: it may be the key itself.
        let v = v.to_str().ok_or(format!("{IDENTITY_ENV} is not UTF-8"))?;
        let text = if v.contains("AGE-SECRET-KEY-") || v.contains('\n') {
            v.to_owned()
        } else if v.trim_start().starts_with("age1") {
            return Err(format!(
                "{IDENTITY_ENV} holds a public key (a recipient); it needs the secret key (AGE-SECRET-KEY-PQ-1… or AGE-SECRET-KEY-1…) or the path of an identity file"
            )
            .into());
        } else {
            let path = Path::new(v);
            // Agents use what the host gave them, not the user's own file under another name.
            if default_identity_file().is_some_and(|d| same_file(&d, path)) {
                if agent {
                    return Err(AGENT_REFUSAL.into());
                }

                confirm_agent_off()?;
            }

            std::fs::read_to_string(path).map_err(|e| format!("{IDENTITY_ENV}: cannot read the identity file it names ({})", e.kind()))?
        };
        return AgeIdentity::parse(&text)
            .map(Some)
            .map_err(|_| format!("{IDENTITY_ENV}: not an age identity").into());
    }

    if agent {
        return Ok(None);
    }

    let Some(path) = default_identity_file() else {
        return Ok(None);
    };

    if !path.is_file() {
        return Ok(None);
    }

    confirm_agent_off()?;
    AgeIdentity::parse(&read_text(&path)?)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()).into())
}

/// Before reading the user's own key with agent mode turned off while a coding agent
/// seems to run: asks the user on the terminal, not stdin, so a piped "yes" does not
/// count. This stops accidents only; an agent that wants the key can read the file.
fn confirm_agent_off() -> R<()> {
    use std::io::{BufRead as _, Write as _};

    /// The answer, asked once per run.
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    let Some(name) = AGENT_OFF_BY.get() else {
        return Ok(());
    };

    let allowed = *ALLOWED.get_or_init(|| {
        // shortcut: /dev/tty only, so Windows refuses; use CONIN$/CONOUT$ there if needed.
        let Ok(mut tty) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty") else {
            return false;
        };
        let _ = write!(
            tty,
            "nvf: agent mode is off, but {name} seems to run this command. Let it use your key to open sealed values? [y/N] "
        );
        let mut answer = String::new();
        let _ = std::io::BufReader::new(tty).read_line(&mut answer);
        matches!(answer.trim(), "y" | "Y" | "yes" | "Yes")
    });

    if allowed {
        Ok(())
    } else {
        Err(format!("agent mode was turned off while {name} runs, and the user did not confirm on the terminal; {AGENT_REFUSAL}").into())
    }
}

/// The user's own identity file, `nova/identities` in the configuration directory.
fn default_identity_file() -> Option<PathBuf> {
    novafile_schema::catalog::config_dir().map(|d| d.join("nova").join("identities"))
}

/// What agents are told when a step needs a key: no place where one could be found.
const AGENT_REFUSAL: &str =
    "the document is sealed, and agents do not unseal it or seal into it. Do not look for a key or turn agent mode off: ask the user to run this step";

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

/// What a step does with the data key: writes are checked harder (see [`check_pin`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// Unseal to read.
    Read,
    /// Seal new values under the key.
    Write,
}

/// The data key of a document with `stanzas`, unwrapped with the user's identity.
fn data_key(stanzas: &[Stanza], file: &Path, agent: bool, use_: Use) -> R<DataKey> {
    let age = identity(agent).map_err(|e| format!("{}: {}", file.display(), e.0))?;
    let pass = passphrase()?;
    let mut ids: Vec<&dyn Identity> = Vec::new();
    ids.extend(age.as_ref().map(|i| i as &dyn Identity));
    ids.extend(pass.as_ref().map(|p| p as &dyn Identity));
    if ids.is_empty() {
        return Err(if agent {
            // No directions: they would tell an agent where a key could be found.
            format!("{}: {AGENT_REFUSAL}", file.display())
        } else {
            format!(
                "{}: the document is sealed; set {IDENTITY_ENV} to an age identity (or put one in ~/.config/nova/identities, see `nvf keygen`), or {PASSPHRASE_HINT} for a passphrase",
                file.display()
            )
        }
        .into());
    }

    let (key, at) = novafile_seal::unwrap_key_at(stanzas, &ids).map_err(|e| match e {
        novafile_seal::Error::NoKey => {
            let mine = age
                .as_ref()
                .map(|i| i.recipients().iter().map(ToString::to_string).collect::<Vec<_>>().join(", "));
            format!(
                "{}: none of its {} @seal line(s) is for your key{}; ask someone who can unseal it to run `nvf seal {} --recipient <your public key>`",
                file.display(),
                stanzas.len(),
                mine.map(|m| format!(" ({m})")).unwrap_or_default(),
                file.display()
            )
        }
        e => format!("{}: {e}", file.display()),
    })?;
    if let Some(warning) = label_mismatch(&stanzas[at], age.as_ref()) {
        if use_ == Use::Write {
            return Err(format!("{}: {warning}", file.display()).into());
        }

        eprintln!("warning: {}: {warning}", file.display());
    }

    check_pin(file, &key, use_, agent)?;

    Ok(key)
}

/// The `@seal` line that `age` unwrapped names another recipient in its label: someone
/// edited the header, and a rotation that trusted the labels would lock you out.
fn label_mismatch(stanza: &Stanza, age: Option<&AgeIdentity>) -> Option<String> {
    let age = age.filter(|_| stanza.kind == novafile_seal::AGE_KIND && !stanza.label.is_empty())?;
    let mine: Vec<String> = age.recipients().iter().map(ToString::to_string).collect();
    (!mine.contains(&stanza.label)).then(|| {
        let short: Vec<String> = mine.iter().map(|m| novafile_seal::short(m)).collect();
        format!(
            "the @seal line your key opens is labelled {}, but your key is {}: someone edited the header",
            stanza.short_label(),
            short.join(", ")
        )
    })
}

/// The file of known data keys: `<key id> <path>` lines, outside every project.
fn pins_file() -> Option<PathBuf> {
    novafile_schema::catalog::config_dir().map(|d| d.join("nova").join("known-keys"))
}

/// The pinned key id of `file`, and the lines of the pins file.
fn pins(file: &Path) -> (Option<String>, Vec<String>, String) {
    let name = file.canonicalize().unwrap_or_else(|_| file.to_path_buf()).display().to_string();
    let lines: Vec<String> = pins_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.lines().map(str::to_owned).collect())
        .unwrap_or_default();
    let pinned = lines
        .iter()
        .find_map(|l| l.split_once(' ').filter(|(_, p)| *p == name).map(|(id, _)| id.to_owned()));
    (pinned, lines, name)
}

/// Remembers `key` as the data key of `file`.
fn pin(file: &Path, key: &DataKey) -> R<()> {
    let Some(path) = pins_file() else { return Ok(()) };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }

    // Two runs pinning at once would each write back what they read, losing a pin.
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let _lock = crate::lock(&path)?;
    let (_, lines, name) = pins(file);
    let mut lines: Vec<String> = lines.into_iter().filter(|l| l.split_once(' ').is_none_or(|(_, p)| p != name)).collect();
    lines.push(format!("{} {name}", key.id()));
    write_atomic(&path, format!("{}\n", lines.join("\n")).as_bytes())
}

/// Trust on first use: the first key seen for `file` is remembered outside the
/// project. Anyone who can write the file can replace its data key with one they hold,
/// and would then read every value sealed into it; so a write under a key that is not
/// the remembered one is refused until `nvf secret trust`, and a read warns.
/// Agents are checked against a remembered key but never remember one.
fn check_pin(file: &Path, key: &DataKey, use_: Use, agent: bool) -> R<()> {
    match pins(file).0 {
        None if agent => Ok(()),
        None => pin(file, key),
        Some(id) if id == key.id() => Ok(()),
        Some(_) => {
            let why = format!(
                "the data key of {} is not the one you last used (a teammate rotated it, or someone replaced it to read what you seal next); check the history of its @seal lines, then run `nvf secret trust {}`",
                file.display(),
                file.display()
            );
            if use_ == Use::Write {
                return Err(why.into());
            }

            eprintln!("warning: {why}");
            Ok(())
        }
    }
}

/// `nvf secret trust`: remember the current data key of `file` after a rotation.
pub(crate) fn trust(file: &Path, agent: bool) -> R<()> {
    if agent {
        return Err("agents do not decide which keys to trust; ask the user to run `nvf secret trust`".into());
    }

    let o = open(file)?;
    let key = data_key(&o.stanzas, file, agent, Use::Read)?;
    pin(file, &key)?;
    eprintln!("trusted the data key {} of {}, sealed for:", key.id(), file.display());
    print_recipients(&o.stanzas);
    Ok(())
}

/// The recipients of `stanzas` on stderr, one per line.
fn print_recipients(stanzas: &[Stanza]) {
    for s in stanzas {
        let who = if s.label.is_empty() { "(no label)".to_owned() } else { s.short_label() };
        eprintln!("  {} {who}", s.mechanism());
    }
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
        let pass = self::passphrase()?.ok_or(format!("--passphrase needs {PASSPHRASE_HINT}"))?;
        out.push(Box::new(pass));
    }

    let (required, _) = required()?;
    let mut ages: Vec<AgeRecipient> = Vec::new();
    if !given.is_empty() {
        for r in given {
            ages.push(r.parse::<AgeRecipient>().map_err(|e| e.to_string())?);
        }
    } else if let Some(id) = identity(agent)? {
        ages.extend(id.recipients());
    } else if out.is_empty() && required.is_empty() && agent {
        return Err(AGENT_REFUSAL.into());
    } else if out.is_empty() && required.is_empty() {
        return Err(format!(
            "no recipient: pass --recipient age1…, or set {IDENTITY_ENV} (or ~/.config/nova/identities) to seal for your own key (`nvf keygen` makes one), or --passphrase with {PASSPHRASE_HINT}"
        )
        .into());
    }

    // Every new key is wrapped for the required recipients too, such as a break-glass key.
    for r in required {
        if !ages.iter().any(|a| a.to_string() == r.to_string()) {
            ages.push(r);
        }
    }

    out.extend(ages.into_iter().map(|r| Box::new(r) as Box<dyn Recipient>));
    Ok(out)
}

/// The environment variable naming the recipients file.
const RECIPIENTS_ENV: &str = "NOVA_RECIPIENTS";

/// The recipients file: `NOVA_RECIPIENTS`, else `nova/recipients` in the user's
/// configuration directory. Never a file in the project: the team decides whether to
/// commit one and point `NOVA_RECIPIENTS` at it (in CI, for example).
fn recipients_file() -> Option<(PathBuf, bool)> {
    match std::env::var_os(RECIPIENTS_ENV).filter(|v| !v.is_empty()) {
        Some(p) => Some((PathBuf::from(p), true)),
        None => novafile_schema::catalog::config_dir().map(|d| (d.join("nova").join("recipients"), false)),
    }
}

/// The recipients every sealed document must have, such as a break-glass key: the age
/// public keys of the recipients file, one per line, `#` starting a comment.
///
/// # Errors
///
/// A file `NOVA_RECIPIENTS` names that cannot be read, a line that is not an age
/// recipient, or a secret key: the file is for public keys only.
pub(crate) fn required() -> R<(Vec<AgeRecipient>, Option<PathBuf>)> {
    let Some((path, named)) = recipients_file() else {
        return Ok((Vec::new(), None));
    };

    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !named => return Ok((Vec::new(), None)),
        Err(e) => return Err(format!("{}: cannot read the recipients file ({})", path.display(), e.kind()).into()),
    };

    let out = novafile_seal::parse_recipients(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((out, Some(path)))
}

/// The required recipients that `stanzas` lacks, by their labels. Labels are not
/// authenticated, so this finds forgotten recipients, not removed access.
pub(crate) fn missing_required(stanzas: &[Stanza]) -> R<Vec<String>> {
    let (required, _) = required()?;
    let labels: Vec<&str> = stanzas.iter().filter(|s| s.kind == novafile_seal::AGE_KIND).map(|s| s.label.as_str()).collect();
    Ok(required.iter().map(ToString::to_string).filter(|r| !labels.contains(&r.as_str())).collect())
}

/// `l` with its `@file` and `@env` references fetched (proposal 0013), for `--resolve`:
/// files under `NOVA_SECRETS_DIR`, variables from the environment. Agents do not fetch:
/// a reference may name a secret the document does not hold.
pub(crate) fn fetched(l: &Loaded, file: &Path, schema: Option<&Schema>, agent: bool) -> R<Loaded> {
    if agent {
        return Err("agents do not fetch @file and @env values, which may be secrets; leave --resolve to the user".into());
    }

    let dir = std::env::var_os("NOVA_SECRETS_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let sources = novafile_seal::Sources {
        secrets_dir: dir.as_deref(),
        environment: true,
        ..novafile_seal::Sources::default()
    };
    // The document's own schema types the fetched text; without one it stays text.
    let found;
    let schema = match schema {
        Some(s) => Some(s),
        None => match l.directives.iter().find(|(n, _)| n == "schema").map(|(_, r)| r.as_str()) {
            Some(r) => {
                found = lookup(r, &[], start_of(file), false).ok().map(|(s, _)| s);
                found.as_ref()
            }
            None => None,
        },
    };
    // Without the schema nothing shows whether an @file stands in a classified place.
    if schema.is_none()
        && novafile_seal::references(&l.value)
            .iter()
            .any(|r| matches!(r, novafile_value::Reference::File(_)))
    {
        return Err(format!(
            "{}: @file references are fetched only with the document's schema, which says where secrets may stand",
            file.display()
        )
        .into());
    }

    let value = novafile_seal::resolve_references(&l.value, schema, &mut |r| sources.fetch(r)).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Loaded {
        directives: l.directives.clone(),
        value,
    })
}

/// Lint findings for a sealed document `src` that lacks recipients of the recipients file.
pub(crate) fn missing_recipient_findings(src: &str) -> R<Vec<novafile_lint::Finding>> {
    let Ok(doc) = novafile_text::parse_document(src) else {
        return Ok(Vec::new());
    };
    let Ok(stanzas) = novafile_seal::stanzas(&doc.directives) else {
        return Ok(Vec::new());
    };
    if stanzas.is_empty() {
        return Ok(Vec::new());
    }

    // The first @seal line carries the findings.
    let start = src.find("@seal ").unwrap_or(0);
    let end = src[start..].find('\n').map_or(src.len(), |e| start + e);
    let path = required()?.1.map(|p| p.display().to_string()).unwrap_or_default();
    Ok(missing_required(&stanzas)?
        .iter()
        .map(|r| novafile_lint::Finding {
            rule: "sealed-missing-recipient",
            level: novafile_lint::Level::Warning,
            message: format!(
                "no @seal line for {}, which {path} requires; run `nvf seal FILE` with a key to add it",
                novafile_seal::short(r)
            ),
            start,
            end,
            fix: None,
        })
        .collect())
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

/// Whether `nvf seal` makes a new data key, and for whom.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rotate {
    /// Keep the key.
    No,
    /// A new key for the recipients given with `--recipient` (and `--passphrase`).
    Given,
    /// A new key for the recipients the header names: its labels, which anyone who can
    /// write the file can edit, so they are printed.
    Keep,
}

/// The switches of `nvf seal`.
#[derive(Clone, Copy)]
pub(crate) struct SealFlags {
    /// Wrap the key under `NOVA_PASSPHRASE` too.
    pub(crate) passphrase: bool,
    /// Seal `@personal` values too.
    pub(crate) personal: bool,
    /// Re-encrypt under a new data key.
    pub(crate) rotate: Rotate,
}

/// `nvf seal`: seal every classified value in place.
pub(crate) fn seal(file: &Path, given: &[String], flags: SealFlags, agent: bool) -> R<()> {
    let SealFlags { passphrase, personal, rotate } = flags;
    let _lock = crate::lock(file)?;
    let o = open(file)?;
    if o.stanzas.is_empty() && o.value.contains_sealed() {
        return Err(format!("{}: {}", file.display(), novafile_seal::Error::KeyLost).into());
    }

    if rotate == Rotate::Given && given.is_empty() && !passphrase {
        return Err(unnamed_recipients(file, &o.stanzas).into());
    }

    let personal = personal || novafile_seal::seals_personal(&o.value, &o.schema).map_err(|e| e.to_string())?;
    let clear = clear_places(&o.value, &o.schema, personal)?;
    let rotating = rotate != Rotate::No;
    let (value, stanzas, key) = if o.stanzas.is_empty() || rotating {
        let clear_value = if o.stanzas.is_empty() {
            o.value.clone()
        } else {
            // A rotation trusts the key it re-encrypts from, and with --keep-recipients the labels.
            let old = data_key(&o.stanzas, file, agent, Use::Write)?;
            let age = identity(agent)?;
            novafile_seal::unseal_allowing_clear_with(&o.value, &o.schema, Some(&old), &ids(age.as_ref())).map_err(|e| e.to_string())?
        };

        // A rotation keeps the age recipients and the passphrase the header names, unless
        // others are given; a stanza of another kind cannot be wrapped again here, and
        // dropping it would lock its key service out.
        if rotate == Rotate::Keep && !o.stanzas.iter().all(rewrappable) {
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
        let keep = rotate == Rotate::Keep;
        let keep_pass = keep && o.stanzas.iter().any(|s| s.kind == novafile_seal::ARGON2ID_KIND);
        if keep_pass && self::passphrase()?.is_none() {
            return Err(format!(
                "{}: the header has a passphrase @seal line; set {PASSPHRASE_HINT} to keep it, or name the recipients with --recipient to drop it",
                file.display()
            )
            .into());
        }

        let rs = if keep && labels.is_empty() {
            recipients(&[], true, agent)?
        } else {
            recipients(if keep { &labels } else { given }, passphrase || keep_pass, agent)?
        };
        let key = DataKey::generate();
        let v = novafile_seal::seal(&clear_value, &o.schema, &key, personal).map_err(|e| e.to_string())?;
        let stanzas = wrap(&key, &rs)?;
        if rotating {
            report_rotation(file, &key, &o.stanzas, &stanzas);
        }

        (v, stanzas, key)
    } else {
        let key = data_key(&o.stanzas, file, agent, Use::Write)?;
        let v = sealed_replacing_write_only(&o, file, &key, personal, agent)?;
        let mut stanzas = o.stanzas.clone();
        let new_pass = passphrase && !stanzas.iter().any(|s| s.kind == novafile_seal::ARGON2ID_KIND);
        let labels: Vec<&str> = stanzas.iter().map(|s| s.label.as_str()).collect();
        // Given recipients, and required ones the document lacks.
        let wanted: Vec<String> = given.iter().cloned().chain(missing_required(&o.stanzas)?).collect();
        let mut fresh: Vec<String> = wanted.into_iter().filter(|r| !labels.contains(&r.as_str())).collect();
        fresh.dedup();
        if !fresh.is_empty() {
            stanzas.extend(wrap(&key, &recipients(&fresh, new_pass, agent)?)?);
        } else if new_pass {
            let pass = self::passphrase()?.ok_or(format!("--passphrase needs {PASSPHRASE_HINT}"))?;
            stanzas.extend(wrap(&key, &[Box::new(pass) as Box<dyn Recipient>])?);
        }

        if stanzas.len() > o.stanzas.len() {
            eprintln!("{} is now sealed for:", file.display());
            print_recipients(&stanzas);
        }

        (v, stanzas, key)
    };

    write_atomic(file, render(&o.src, &value, &stanzas, file)?.as_bytes())?;
    // A new key is ours: remember it once the file holds it, so later writes pass.
    remember_after_write(file, &key, agent)?;

    if stanzas.len() == 1 && o.stanzas.len() <= 1 && !rotating {
        eprintln!(
            "note: only one key opens {}; add a second recipient (a teammate, or an offline backup key) with --recipient, or losing that key loses the values",
            file.display()
        );
    }
    if !clear.is_empty() {
        eprintln!(
            "sealed {} value(s): {}\nwarning: their clear values remain in version control history and backups; rotate those secrets",
            clear.len(),
            clear.join(", ")
        );
    }

    Ok(())
}

/// The error of `--rotate` without recipients: the header's, to pass on deliberately.
fn unnamed_recipients(file: &Path, stanzas: &[Stanza]) -> String {
    let mut names: Vec<String> = stanzas.iter().map(|s| format!("{} {}", s.mechanism(), s.short_label())).collect();
    names.dedup();
    format!(
        "{}: --rotate needs the recipients of the new key. Pass each with --recipient (and --passphrase to keep a passphrase), or --keep-recipients for those the header names, which anyone who can write the file can edit:\n  {}",
        file.display(),
        names.join("\n  ")
    )
}

/// Tells who could open the document before and after a rotation.
fn report_rotation(file: &Path, key: &DataKey, before: &[Stanza], after: &[Stanza]) {
    eprintln!("new data key {} of {}; before, sealed for:", key.id(), file.display());
    print_recipients(before);
    eprintln!("now sealed for:");
    print_recipients(after);
    // A passphrase line gets a new salt, so it counts by kind.
    let who = |s: &Stanza| {
        if s.kind == novafile_seal::ARGON2ID_KIND {
            s.kind.clone()
        } else {
            format!("{} {}", s.mechanism(), s.label)
        }
    };
    let now: Vec<String> = after.iter().map(who).collect();
    if before.iter().any(|s| !now.contains(&who(s))) {
        eprintln!("warning: removed recipients saw these values; rotate the secrets themselves");
    }

    eprintln!("note: branches that seal values under the old key must be merged first, or their values sealed again");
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

        crate::write_new_private(&path, text.as_bytes()).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                let public = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|t| AgeIdentity::parse(&t).ok())
                    .map(|i| i.recipients().iter().map(ToString::to_string).collect::<Vec<_>>().join(", "));
                return match public {
                    Some(p) => format!("{} exists; its public key is {p} (use -o FILE for another identity)", path.display()),
                    None => format!("{} exists (use -o FILE for another identity)", path.display()),
                };
            }

            format!("{}: {e}", path.display())
        })?;
        eprintln!("wrote {}", path.display());
    }

    eprintln!("public key (pass it to `nvf seal --recipient`):");
    // With -o -, stdout is the identity file, so the key goes beside it.
    if output == Some(Path::new("-")) {
        eprintln!("{recipient}");
    } else {
        println!("{recipient}");
    }

    Ok(())
}

/// `nvf unseal`: print the document with every value in clear, never in place.
pub(crate) fn unseal(file: &Path, output: Option<&Path>, agent: bool) -> R<()> {
    if let Some(out) = output.filter(|o| *o != Path::new("-")) {
        let dir = out.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if same_file(out, file) || inside_project(dir, file) {
            return Err(format!(
                "{}: nvf unseal does not write clear values into the project, where they could be read or committed; choose a path outside it, or stdout",
                out.display()
            )
            .into());
        }
    }

    let o = open(file)?;
    let key = data_key(&o.stanzas, file, agent, Use::Read)?;
    let age = identity(agent)?;
    let clear = novafile_seal::unseal_with(&o.value, &o.schema, Some(&key), &ids(age.as_ref())).map_err(|e| format!("{}: {e}", file.display()))?;
    let text = render(&o.src, &clear, &[], file)?;
    match output.filter(|o| *o != Path::new("-")) {
        // Readable by you only, and never over another file.
        Some(out) => crate::write_new_private(out, text.as_bytes()).map_err(|e| format!("{}: {e}", out.display()).into()),
        None => crate::out(text.as_bytes(), None),
    }
}

/// Whether `a` and `b` name the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// The key of `o` with the required recipients it lacks added, as `nvf seal` adds them,
/// or a new key wrapped for the identity's recipients if `o` is not sealed yet.
fn key_or_new(o: &Opened, file: &Path, agent: bool) -> R<(DataKey, Vec<Stanza>)> {
    if !o.stanzas.is_empty() {
        let key = data_key(&o.stanzas, file, agent, Use::Write)?;
        let missing = missing_required(&o.stanzas)?;
        let mut stanzas = o.stanzas.clone();
        for r in required()?.0.into_iter().filter(|r| missing.contains(&r.to_string())) {
            stanzas.push(r.wrap(&key).map_err(|e| e.to_string())?);
        }

        if stanzas.len() > o.stanzas.len() {
            eprintln!("{} is now sealed for:", file.display());
            print_recipients(&stanzas);
        }

        return Ok((key, stanzas));
    }

    if o.value.contains_sealed() {
        return Err(format!("{}: {}", file.display(), novafile_seal::Error::KeyLost).into());
    }

    let key = DataKey::generate();
    let st = wrap(&key, &recipients(&[], false, agent)?)?;
    Ok((key, st))
}

/// `clear` (the edited clear document) sealed again, keeping the ciphertexts of unchanged values.
fn resealed(o: &Opened, clear: &Value, key: &DataKey) -> R<Value> {
    Ok(o.doc.reseal(&o.schema, clear, key).map_err(|e| match e {
        novafile_seal::Error::Invalid(i) => crate::issues(&i),
        e => e.to_string(),
    })?)
}

/// `nvf secret set`: set one classified value from stdin, sealed, without a clear file.
pub(crate) fn secret_set(file: &Path, path: &str, typed: bool, write_only: bool, given: &[String], agent: bool) -> R<()> {
    let _lock = crate::lock(file)?;
    let o = open(file)?;
    let at = novafile_text::Path::parse(path)?;
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input).map_err(|e| format!("stdin: {e}"))?;
    let input = novafile_seal::without_newline(&input);
    let new = if typed {
        // As editors set values: text that reads as a string stays whole, `#` and quotes included.
        novafile_seal::input_value(&o.schema, &at, input)
    } else {
        Value::String(input.to_owned())
    };

    // Issue messages about classified values never show them.
    let shown = |e: novafile_seal::Error| match e {
        novafile_seal::Error::Invalid(i) => crate::issues(&i),
        e @ novafile_seal::Error::Unclassified(_) => format!("{e}; use nvf patch"),
        e => e.to_string(),
    };
    let keyed = if o.stanzas.is_empty() {
        Some(key_or_new(&o, file, agent)?)
    } else if write_only {
        None
    } else {
        match key_or_new(&o, file, agent) {
            Ok(k) => Some(k),
            // Without a key that opens the document, a write-only value can still be written.
            Err(e) => {
                eprintln!("note: {}; writing a write-only value instead", e.0);
                None
            }
        }
    };

    let Some((key, stanzas)) = keyed else {
        let rs = write_only_recipients(&o, file, given)?;
        let refs: Vec<&dyn Recipient> = rs.iter().map(|r| r as &dyn Recipient).collect();
        let v = o.doc.set_write_only(&o.schema, &at, new, &refs).map_err(shown)?;
        write_atomic(file, render(&o.src, &v, &o.stanzas, file)?.as_bytes())?;
        eprintln!("{}: {path} is sealed write-only for:", file.display());
        for r in &rs {
            eprintln!("  {}", novafile_seal::short(&r.to_string()));
        }

        return Ok(());
    };

    let age = identity(agent)?;
    let v = o.doc.set_with(&o.schema, &key, &ids(age.as_ref()), &at, new).map_err(shown)?;
    write_atomic(file, render(&o.src, &v, &stanzas, file)?.as_bytes())?;
    remember_after_write(file, &key, agent)
}

/// The identities that open write-only values: the user's age identity, if any.
fn ids(age: Option<&AgeIdentity>) -> Vec<&dyn Identity> {
    age.map(|i| i as &dyn Identity).into_iter().collect()
}

/// The recipients of a write-only value: `--recipient`, the required recipients, and the
/// header's age recipients once the user confirms them on the terminal. Labels are not
/// authenticated: whoever edited the file could have added their own (proposal 0012.4.4).
fn write_only_recipients(o: &Opened, file: &Path, given: &[String]) -> R<Vec<AgeRecipient>> {
    let mut out: Vec<AgeRecipient> = Vec::new();
    for r in given {
        out.push(r.parse::<AgeRecipient>().map_err(|e| e.to_string())?);
    }

    out.extend(required()?.0);
    let known = |r: &AgeRecipient, out: &[AgeRecipient]| out.iter().any(|o| o.to_string() == r.to_string());
    let mut header: Vec<AgeRecipient> = Vec::new();
    for r in o
        .stanzas
        .iter()
        .filter(|s| s.kind == novafile_seal::AGE_KIND)
        .filter_map(|s| s.label.parse::<AgeRecipient>().ok())
    {
        if !known(&r, &out) && !known(&r, &header) {
            header.push(r);
        }
    }

    if !header.is_empty() && confirm_labels(file, &header) {
        out.extend(header);
    }

    let mut unique: Vec<AgeRecipient> = Vec::new();
    for r in out {
        if !known(&r, &unique) {
            unique.push(r);
        }
    }

    let out = unique;

    if out.is_empty() {
        return Err(format!(
            "{}: no recipient for a write-only value; pass --recipient age1…, or set {RECIPIENTS_ENV}, or confirm the header's recipients on a terminal",
            file.display()
        )
        .into());
    }

    Ok(out)
}

/// Asks on the terminal, not stdin, whether to seal for the header's `recipients`.
fn confirm_labels(file: &Path, recipients: &[AgeRecipient]) -> bool {
    use std::io::{BufRead as _, Write as _};

    // shortcut: /dev/tty only, so Windows never confirms; use CONIN$/CONOUT$ there if needed.
    let Ok(mut tty) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty") else {
        return false;
    };
    let _ = writeln!(tty, "{} names these recipients in its @seal lines:", file.display());
    for r in recipients {
        let _ = writeln!(tty, "  {}", novafile_seal::short(&r.to_string()));
    }

    let _ = write!(tty, "Seal the value for them too? Anyone who edited the file could have added one. [y/N] ");
    let mut answer = String::new();
    let _ = std::io::BufReader::new(tty).read_line(&mut answer);
    matches!(answer.trim(), "y" | "Y" | "yes" | "Yes")
}

/// `o` with its clear values sealed under `key`, and its write-only values replaced by
/// keyed ones where the user's identity opens them (proposal 0012.4.2).
fn sealed_replacing_write_only(o: &Opened, file: &Path, key: &DataKey, personal: bool, agent: bool) -> R<Value> {
    let write_only = novafile_seal::payloads(&o.value)
        .iter()
        .any(|p| novafile_seal::payload_suite(p) == Some(novafile_seal::SUITE_WRITE_ONLY));
    if write_only {
        let age = identity(agent)?;
        match novafile_seal::unseal_allowing_clear_with(&o.value, &o.schema, Some(key), &ids(age.as_ref())) {
            Ok(clear) => return Ok(novafile_seal::reseal(&o.value, &clear, &o.schema, key, personal).map_err(|e| e.to_string())?),
            Err(e) => eprintln!("note: {}: write-only values stay as they are: {e}", file.display()),
        }
    }

    Ok(novafile_seal::seal(&o.value, &o.schema, key, personal).map_err(|e| e.to_string())?)
}

/// After writing `file` sealed under `key`: remember the key, which may be new.
fn remember_after_write(file: &Path, key: &DataKey, agent: bool) -> R<()> {
    if agent { Ok(()) } else { pin(file, key) }
}

/// `nvf edit`: edit the clear document in `$EDITOR`, from a private temporary file
/// outside the project, and seal it again. The editor runs through `sh`, so only on Unix.
pub(crate) fn edit(file: &Path, agent: bool) -> R<()> {
    if cfg!(not(unix)) {
        return Err("nvf edit needs a Unix shell to run the editor; use `nvf secret set`".into());
    }

    if agent {
        return Err(format!("nvf edit opens an editor on clear values; {AGENT_REFUSAL}").into());
    }

    let _lock = crate::lock(file)?;
    let o = open(file)?;
    let (key, stanzas) = key_or_new(&o, file, agent)?;
    let age = identity(agent)?;
    let clear = o.doc.clear_with(&o.schema, &key, &ids(age.as_ref())).map_err(|e| e.to_string())?;
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    if inside_project(&dir, file) {
        return Err(format!(
            "{}: the temporary directory is inside the project, where clear values could be read or committed; set XDG_RUNTIME_DIR or TMPDIR elsewhere",
            dir.display()
        )
        .into());
    }

    // A fresh directory only you can enter, removed whole afterwards with the editor's
    // swap and backup files. shortcut: a killed nvf leaves it behind; sweep stale
    // nvf-edit-* directories at startup if that shows up.
    let private = dir.join(format!("nvf-edit-{}-{}", std::process::id(), &DataKey::generate().id()[2..]));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&private).map_err(|e| format!("{}: {e}", private.display()))?;
    let tmp = private.join(format!("{}.nova", file.file_stem().and_then(|s| s.to_str()).unwrap_or("doc")));
    if let Err(e) = crate::write_new_private(&tmp, render(&o.src, &clear, &[], file)?.as_bytes()) {
        let _ = std::fs::remove_dir_all(&private);
        return Err(format!("{}: {e}", tmp.display()).into());
    }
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
        let unchanged = |e: String| format!("{e}\n{} is unchanged; your edits were discarded", file.display());
        let edited = novafile_text::parse_document(&edited_src)
            .map_err(|e| unchanged(e.to_string()))?
            .value()
            .map_err(|e| unchanged(e.to_string()))?;
        o.schema.validate(&edited).map_err(|i| unchanged(crate::issues(&i)))?;
        // Comments and layout come from the edited text, the `@seal` lines from the file.
        let v = resealed(&o, &edited, &key)?;
        write_atomic(file, render(&edited_src, &v, &stanzas, file)?.as_bytes())?;
        remember_after_write(file, &key, agent)
    })();
    let _ = std::fs::remove_dir_all(&private);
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

/// `l` with its sealed values in clear, for `--reveal`, or why not: there is no key.
/// The caller fails only if what it prints still holds a sealed value.
///
/// # Errors
///
/// A document that does not unseal: a clear value where it seals values, a value that
/// does not decrypt, a missing schema.
pub(crate) fn revealed(l: &Loaded, file: &Path, schema: Option<&Schema>, agent: bool) -> R<Result<Loaded, String>> {
    let found;
    let s = if let Some(s) = schema {
        s
    } else {
        found = schema_of(&l.directives, file)?;
        &found
    };

    let stanzas = stanzas_of(&l.directives)?;
    let key = match data_key(&stanzas, file, agent, Use::Read) {
        Ok(k) => k,
        Err(e) => return Ok(Err(e.0.to_string())),
    };
    let age = identity(agent)?;
    let value = novafile_seal::unseal_with(&l.value, s, Some(&key), &ids(age.as_ref())).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Ok(Loaded {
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

    let key = data_key(&stanzas, file, agent, Use::Write)?;
    let v = novafile_seal::reseal(previous, patched, &schema, &key, personal).map_err(|e| e.to_string())?;
    Ok(Some(render(src, &v, &stanzas, file)?))
}
