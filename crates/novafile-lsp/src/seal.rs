//! Sealed values (proposal 0012) for editors: custom requests that seal, unseal and
//! reseal a document, set one secret, and reveal one value.
//!
//! The server resolves the document's `@schema` as for validation; the client passes
//! the text and the age identity with each request, since a server running in WASI
//! sees neither the user's environment nor their configuration directory. Responses
//! and errors carry clear values only where the request asks for them (`nova/unseal`,
//! `nova/reveal`); clients must not log these requests.

use crate::{Server, Src, parse_data};
use lsp_types::{CodeAction, CodeActionKind, CodeActionOrCommand, Command, Position, Range, Uri};
use novafile_schema::Schema;
use novafile_seal::{AgeIdentity, DataKey, Document, Identity, Recipient, Stanza};
use novafile_text::Path;
use novafile_text::spans::offset_of_utf16;
use serde::Deserialize;
use serde_json::{Value as Json, json};

/// Seals the classified values still in clear: `{ uri, text, identity, personal? }` → `{ text, sealed }`.
pub(crate) const SEAL: &str = "nova/seal";
/// The clear document without `@seal` lines: `{ uri, text, identity }` → `{ text }`.
pub(crate) const UNSEAL: &str = "nova/unseal";
/// The edited clear document sealed again, unchanged values keeping their ciphertexts:
/// `{ uri, text, clear, identity }` → `{ text }`.
pub(crate) const RESEAL: &str = "nova/reseal";
/// One classified value set and sealed: `{ uri, text, identity, path, value }` → `{ text }`.
pub(crate) const SET_SECRET: &str = "nova/setSecret";
/// The clear value at a position: `{ uri, text, identity, position }` → `{ path, value }`.
pub(crate) const REVEAL: &str = "nova/reveal";
/// The classified values present: `{ uri, text }` → `[{ path, class, sealed, range }]`, the
/// range covering the value only.
/// `text` may be a clear document of `uri`, for an editor that hides its values.
pub(crate) const CLASSIFIED: &str = "nova/classified";

/// Every method of this module.
pub(crate) const METHODS: [&str; 6] = [SEAL, UNSEAL, RESEAL, SET_SECRET, REVEAL, CLASSIFIED];

/// Parameters of the sealing requests; each method reads the fields it needs.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Params {
    /// The document, for finding its schema.
    uri: Uri,
    /// The document's current text, sealed or not.
    text: String,
    /// The text of an age identity file.
    identity: Option<String>,
    /// The text of the user's recipients file: public keys every data key is wrapped
    /// for, such as a break-glass key.
    recipients: Option<String>,
    /// `nova/reseal`: the edited clear document.
    clear: Option<String>,
    /// `nova/setSecret`: the path of the value.
    path: Option<String>,
    /// `nova/setSecret`: the new value as typed; a string, or a flow value for other types.
    value: Option<String>,
    /// `nova/reveal`: where the value is.
    position: Option<Position>,
    /// `nova/seal`: seal `@personal` values too.
    #[serde(default)]
    personal: bool,
    /// The id of the data key the client last used for this document (`keyId` of an
    /// earlier result). Writes under another key are refused: whoever replaced the key
    /// could read what is sealed next.
    key_id: Option<String>,
}

/// Starts the error of a write under a data key other than the client's `keyId`;
/// clients ask the user to trust the new key and send its id.
pub(crate) const KEY_CHANGED: &str = "the data key of this document is not the one you last used";

impl Params {
    /// The identity, which every method but `nova/classified` needs.
    fn identity(&self) -> Result<AgeIdentity, String> {
        let text = self
            .identity
            .as_deref()
            .ok_or("no age identity given; set NOVA_IDENTITY or create one with `nvf keygen`")?;
        AgeIdentity::parse(text).map_err(|e| e.to_string())
    }

    /// A required string field.
    fn field<'a>(v: Option<&'a String>, name: &str) -> Result<&'a str, String> {
        v.map(String::as_str).ok_or_else(|| format!("missing parameter `{name}`"))
    }
}

impl Server<'_> {
    /// Answers a sealing request with a JSON result, or a message for the user.
    pub(crate) fn seal_request(&self, method: &str, p: &Params) -> Result<Json, String> {
        let schema = self.seal_schema(p)?;
        let doc = Document::parse(&p.text).map_err(|e| e.to_string())?;
        if method == CLASSIFIED {
            let marks = schema
                .classify_source(&doc.value)
                .map_err(|_| "the document does not conform to its schema".to_owned())?;
            let parsed = parse_data(&p.text).ok().flatten();
            let src = &Src::new(&p.text);
            let list: Vec<Json> = marks
                .iter()
                .map(|(path, class)| {
                    let sealed = path.get(&doc.value).is_ok_and(|v| v.as_sealed().is_some());
                    let range = parsed
                        .as_ref()
                        // A reference names where the value comes from, not the value: nothing to hide.
                        .filter(|_| path.get(&doc.value).is_ok_and(|v| v.as_reference().is_none()))
                        .and_then(|d| d.spans.closest(path).filter(|sp| sp.path == *path))
                        .map(|sp| crate::range(src, sp.value_start(&p.text), sp.end));
                    json!({ "path": path.to_string(), "class": class.to_string(), "sealed": sealed, "range": range })
                })
                .collect();
            return Ok(Json::Array(list));
        }

        let id = p.identity()?;
        let ids = [&id as &dyn Identity];
        let err = |e: novafile_seal::Error| e.to_string();
        // The key to write under: the document's (checked) with the required recipients it
        // lacks added, as `nvf seal` does, or a new one for the user and those recipients.
        // Only writes read the recipients file, so a bad one never stops a read.
        let write_key = || -> Result<(DataKey, Vec<Stanza>), String> {
            let required = novafile_seal::parse_recipients(p.recipients.as_deref().unwrap_or_default()).map_err(|e| format!("recipients file: {e}"))?;
            if !doc.is_sealed() {
                let mut recipients = id.recipients();
                for r in &required {
                    if !recipients.iter().any(|m| m.to_string() == r.to_string()) {
                        recipients.push(r.clone());
                    }
                }

                let rs: Vec<&dyn Recipient> = recipients.iter().map(|r| r as &dyn Recipient).collect();
                return doc.key_or_new(&ids, &rs).map_err(err);
            }

            let key = checked_key(&doc, &id, p.key_id.as_deref(), true)?;
            let mut stanzas = doc.stanzas.clone();
            for r in &required {
                let label = r.to_string();
                if !doc.stanzas.iter().any(|s| s.kind == novafile_seal::AGE_KIND && s.label == label) {
                    stanzas.push(r.wrap(&key).map_err(err)?);
                }
            }

            Ok((key, stanzas))
        };
        match method {
            SEAL => {
                let (key, stanzas) = write_key()?;
                let personal = p.personal || novafile_seal::seals_personal(&doc.value, &schema).map_err(err)?;
                let clear = novafile_seal::clear_places(&doc.value, &schema, personal).map_err(err)?;
                let sealed = novafile_seal::seal(&doc.value, &schema, &key, personal).map_err(err)?;
                Ok(json!({ "text": doc.render(None, &sealed, &stanzas).map_err(err)?, "sealed": clear.len(), "keyId": key.id() }))
            }
            UNSEAL => {
                let key = checked_key(&doc, &id, p.key_id.as_deref(), false)?;
                let clear = doc.clear_with(&schema, &key, &ids).map_err(err)?;
                Ok(json!({ "text": doc.render(None, &clear, &[]).map_err(err)?, "keyId": key.id() }))
            }
            RESEAL => {
                let layout = Params::field(p.clear.as_ref(), "clear")?;
                let clear = novafile_text::parse_document(layout)
                    .and_then(|d| d.value())
                    .map_err(|e| format!("the clear document does not parse: {e}"))?;
                let (key, stanzas) = write_key()?;
                let sealed = doc.reseal(&schema, &clear, &key).map_err(err)?;
                Ok(json!({ "text": doc.render(Some(layout), &sealed, &stanzas).map_err(err)?, "keyId": key.id() }))
            }
            SET_SECRET => {
                let path = Path::parse(Params::field(p.path.as_ref(), "path")?)?;
                let new = novafile_seal::input_value(&schema, &path, Params::field(p.value.as_ref(), "value")?);
                let (key, stanzas) = write_key()?;
                let sealed = doc.set_with(&schema, &key, &ids, &path, new).map_err(err)?;
                Ok(json!({ "text": doc.render(None, &sealed, &stanzas).map_err(err)?, "keyId": key.id() }))
            }
            REVEAL => {
                let pos = p.position.ok_or("missing parameter `position`")?;
                let path = sealed_path_at(&p.text, pos).ok_or("no sealed value here")?;
                let key = checked_key(&doc, &id, p.key_id.as_deref(), false)?;
                let clear = doc.clear_with(&schema, &key, &ids).map_err(err)?;
                let value = path.get(&clear).map_err(|e| e.to_string())?;
                Ok(json!({ "path": path.to_string(), "value": novafile_text::flow_string(value), "keyId": key.id() }))
            }
            _ => Err(format!("unknown method {method}")),
        }
    }

    /// The schema the document names; sealing needs it to know what is classified.
    fn seal_schema(&self, p: &Params) -> Result<Schema, String> {
        let parsed = parse_data(&p.text).map_err(|e| e.message)?.ok_or("templates are not sealed")?;
        let (reference, _) = parsed
            .schema_ref
            .as_ref()
            .ok_or("sealing needs a @schema line: the schema decides which values are classified")?;
        self.find_schema(reference, &p.uri)?
            .ok_or_else(|| format!("no schema in the workspace can read `{reference}`; sealing needs it"))
    }
}

/// The data key of the sealed `doc`, unwrapped with `id`. For a write it must be the key
/// the client expects (if it names one), and the `@seal` line `id` opens must name `id`
/// in its label: a label someone edited would mislead a later rotation.
fn checked_key(doc: &Document, id: &AgeIdentity, expected: Option<&str>, write: bool) -> Result<DataKey, String> {
    let (key, at) = novafile_seal::unwrap_key_at(&doc.stanzas, &[id as &dyn Identity]).map_err(|e| e.to_string())?;
    if !write {
        return Ok(key);
    }

    if expected.is_some_and(|e| e != key.id()) {
        return Err(format!(
            "{KEY_CHANGED} (a teammate rotated it, or someone replaced it to read what you seal next); check the history of its @seal lines before you trust it"
        ));
    }

    let stanza = &doc.stanzas[at];
    let mine: Vec<String> = id.recipients().iter().map(ToString::to_string).collect();
    if stanza.kind == novafile_seal::AGE_KIND && !stanza.label.is_empty() && !mine.contains(&stanza.label) {
        return Err(format!(
            "the @seal line your key opens is labelled {}, but your key is {}: someone edited the header",
            stanza.short_label(),
            mine.iter().map(|m| novafile_seal::short(m)).collect::<Vec<_>>().join(", ")
        ));
    }

    Ok(key)
}

/// The path of the sealed value at `pos` in `text`, or of the sealed value that holds it.
pub(crate) fn sealed_path_at(text: &str, pos: Position) -> Option<Path> {
    let p = parse_data(text).ok()??;
    let off = offset_of_utf16(&Src::new(text), pos.line, pos.character);
    let span = p.spans.at(off)?;
    (0..=span.path.0.len())
        .map(|n| Path(span.path.0[..n].to_vec()))
        .find(|at| at.get(&p.value).is_ok_and(|v| v.as_sealed().is_some()))
}

impl Server<'_> {
    /// Code actions for the client's sealing commands, when it has them: "Seal secrets"
    /// on a classified value stored in clear, "Set secret…" on a classified value.
    pub(crate) fn seal_actions(&self, uri: &Uri, at: Range) -> Vec<CodeActionOrCommand> {
        let Some((text, p)) = self.parsed(uri).filter(|_| self.seal_commands) else {
            return vec![];
        };
        let Some(schema) = self.schema_for(&p, uri) else { return vec![] };
        let Ok(marks) = schema.classify_source(&p.value) else { return vec![] };
        // Only the places sealing seals: personal values only where the document seals them.
        let personal = novafile_seal::seals_personal(&p.value, &schema).unwrap_or(false);
        let marks: Vec<_> = marks.into_iter().filter(|(_, c)| personal || *c == novafile_schema::Class::Secret).collect();
        let src = &Src::new(text);
        // The classified place on the requested lines, outermost first.
        let Some(path) = marks.iter().map(|(path, _)| path).find(|path| {
            p.spans.closest(path).is_some_and(|sp| {
                let r = crate::range(src, sp.start, sp.end);
                sp.path == **path && r.start.line <= at.end.line && r.end.line >= at.start.line
            })
        }) else {
            return vec![];
        };

        let command = |title: String, id: &str, args: Vec<Json>| {
            CodeActionOrCommand::CodeAction(CodeAction {
                title: title.clone(),
                kind: Some(CodeActionKind::QUICKFIX),
                command: Some(Command {
                    title,
                    command: id.to_owned(),
                    arguments: Some(args),
                }),
                ..Default::default()
            })
        };

        let mut out = Vec::new();
        if novafile_seal::clear_places(&p.value, &schema, personal).is_ok_and(|c| c.contains(path)) {
            out.push(command("Seal the secrets of this document".into(), "novafile.sealDocument", vec![json!(uri)]));
        }

        out.push(command(
            format!("Set secret `{path}`…"),
            "novafile.setSecret",
            vec![json!(uri), json!(path.to_string())],
        ));
        out
    }
}
