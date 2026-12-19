//! Sealing and unsealing classified values (proposal 0012).
#![cfg(feature = "age")]

use age::secrecy::ExposeSecret as _;
use novafile_schema::{Schema, parse_schema};
use novafile_seal::{AgeIdentity, AgeRecipient, DataKey, Error, Identity, Recipient, seal, stanzas, unseal, unwrap_key, with_seal_lines, wrap_key};
use novafile_text::{Path, Profile};
use novafile_value::Value;

/// A schema with secrets in keyed and unkeyed lists, a typed secret and a classified record.
const OPS: &str = "@schema acme.example/ops@1.0.0
@root Doc

record Credentials @secret:
  user: string
  password: string

record Service:
  id: string @key
  db_url: string @secret
  pin?: u16 @secret
  owner?: string @personal
  admin?: Credentials

record Doc:
  services: list<Service>
  tokens?: list<string @secret>
  note?: string
";

/// A document with clear values for every class.
const DOC: &str = "services:
  - id: api
    db_url: \"postgres://u:hunter2@db/x\"
    pin: 4711
    owner: ada@example.org
    admin: {user: root, password: toor}
  - id: web
    db_url: \"https://example.org/\"
tokens: [tok-1, tok-2]
note: hello
";

/// The schema of the example.
fn schema() -> Schema {
    parse_schema(OPS).unwrap()
}

/// The value at `path` in `v`.
fn at<'v>(v: &'v Value, path: &str) -> &'v Value {
    Path::parse(path).unwrap().get(v).unwrap()
}

/// Sealing hides every secret from the text, keeps clear values, and unsealing
/// restores the document, typed: the pin comes back as an int.
#[test]
fn round_trip_keeps_types_and_hides_secrets() {
    let (s, key) = (schema(), DataKey::generate());
    let doc = novafile_text::parse(DOC).unwrap();
    let sealed = seal(&doc, &s, &key, false).unwrap();
    let text = novafile_text::to_text(&sealed, Profile::Human);
    for secret in ["hunter2", "4711", "toor", "tok-1"] {
        assert!(!text.contains(secret), "{secret} leaked:\n{text}");
    }

    assert!(text.contains("ada@example.org") && text.contains("hello"), "{text}");
    s.validate(&sealed).unwrap();
    let back = unseal(&novafile_text::parse(&text).unwrap(), &s, &key).unwrap();
    assert_eq!(back, doc);
    assert_eq!(at(&back, "services[0].pin"), &Value::Int(4711));
}

/// `personal` also seals personal values.
#[test]
fn personal_values_seal_on_request() {
    let (s, key) = (schema(), DataKey::generate());
    let doc = novafile_text::parse(DOC).unwrap();
    let sealed = seal(&doc, &s, &key, true).unwrap();
    assert!(at(&sealed, "services[0].owner").as_sealed().is_some());
    assert_eq!(unseal(&sealed, &s, &key).unwrap(), doc);
}

/// Resealing keeps existing ciphertexts, so only changed values change.
#[test]
fn resealing_is_stable() {
    let (s, key) = (schema(), DataKey::generate());
    let sealed = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    assert_eq!(seal(&sealed, &s, &key, false).unwrap(), sealed);
}

/// A ciphertext moved to another secret field does not decrypt.
#[test]
fn moved_ciphertext_fails() {
    let (s, key) = (schema(), DataKey::generate());
    let mut sealed = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    let api = at(&sealed, "services[0].db_url").clone();
    *novafile_patch::get_mut(&mut sealed, &Path::parse("services[1].db_url").unwrap()).unwrap() = api;
    assert!(matches!(unseal(&sealed, &s, &key), Err(Error::Decrypt(p)) if p.contains("[id=web]")));
}

/// Reordering a keyed list keeps every value decryptable, since its elements are
/// named by key, not position.
#[test]
fn keyed_reorder_still_unseals() {
    let (s, key) = (schema(), DataKey::generate());
    let doc = novafile_text::parse(DOC).unwrap();
    let mut sealed = seal(&doc, &s, &key, false).unwrap();
    let Some(Value::List(l)) = sealed.as_record_mut().and_then(|r| r.get_mut("services")) else {
        panic!()
    };
    l.reverse();
    let back = unseal(&sealed, &s, &key).unwrap();
    assert_eq!(at(&back, "services[1].pin"), &Value::Int(4711));
}

/// Another key is named by its id before anything is decrypted.
#[test]
fn wrong_key_fails() {
    let s = schema();
    let key = DataKey::generate();
    let sealed = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    let other = DataKey::generate();
    match unseal(&sealed, &s, &other) {
        Err(Error::OtherKey { found, expected, .. }) => assert_eq!((found, expected), (key.id(), other.id())),
        e => panic!("{e:?}"),
    }
}

/// Suite 2 payloads carry the key id and pad to 32 bytes, so short values look alike.
#[test]
fn payloads_name_their_key_and_hide_short_lengths() {
    let s = schema();
    let key = DataKey::generate();
    let a = novafile_seal::seal_value(&Value::Int(1), &s, &Path::parse("x").unwrap(), &key).unwrap();
    let b = novafile_seal::seal_value(&Value::String("twenty characters!!!".into()), &s, &Path::parse("x").unwrap(), &key).unwrap();
    let (a, b) = (a.as_sealed().unwrap(), b.as_sealed().unwrap());
    assert_eq!(a.len(), b.len());
    assert_eq!(a.len(), 1 + 12 + 24 + 32 + 16);
    assert_eq!(novafile_seal::payload_key_id(a), Some(key.id()));
    assert_eq!(novafile_seal::payload_suite(a), Some(2));
}

/// Without the data key, a value can be sealed for the age recipients; an identity
/// opens it, the data key alone does not, and the next keyed write replaces it.
#[test]
fn write_only_values_open_with_an_identity_and_are_resealed() {
    let s = schema();
    let key = DataKey::generate();
    let (id_text, recipient) = AgeIdentity::generate();
    let id = AgeIdentity::parse(&id_text).unwrap();
    let x25519: AgeRecipient = "age1jysc4hy9723wlcccnq4ytk4snh98kd6jcytf6cag29magmuj2q8sk3qrys".parse().unwrap();
    let clear = novafile_text::parse(DOC).unwrap();
    let sealed = seal(&clear, &s, &key, false).unwrap();
    let path = Path::parse("services[0].pin").unwrap();
    let stable = Path::parse("services[id=api].pin").unwrap();
    let wo = novafile_seal::seal_value_write_only(&Value::Int(99), &s, &stable, &[&recipient, &x25519]).unwrap();
    assert_eq!(novafile_seal::payload_suite(wo.as_sealed().unwrap()), Some(3));
    let mut doc = sealed.clone();
    *novafile_patch::get_mut(&mut doc, &path).unwrap() = wo;

    assert!(matches!(unseal(&doc, &s, &key), Err(Error::WriteOnly(p)) if p == "services[id=api].pin"));
    let open = novafile_seal::unseal_with(&doc, &s, Some(&key), &[&id]).unwrap();
    assert_eq!(at(&open, "services[0].pin"), &Value::Int(99));

    let resealed = novafile_seal::reseal(&doc, &open, &s, &key, false).unwrap();
    let pin = path.get(&resealed).unwrap().as_sealed().unwrap();
    assert_eq!(novafile_seal::payload_suite(pin), Some(2));
    assert_eq!(unseal(&resealed, &s, &key).unwrap(), open);
}

/// A sealed value where the schema has no class is invalid, so it cannot be used to
/// hide unclassified data.
#[test]
fn sealed_in_unclassified_place_is_invalid() {
    let s = schema();
    let doc = novafile_text::parse("services: []\nnote: @sealed(\"AQID\")\n").unwrap();
    let issues = s.validate(&doc).unwrap_err();
    assert!(issues[0].message.contains("not classified"), "{issues:?}");
}

/// A sealed value whose clear value does not fit its type fails like any invalid value.
#[test]
fn unsealed_value_is_type_checked() {
    let (s, key) = (schema(), DataKey::generate());
    let stable = Path::parse("services[id=api].pin").unwrap();
    let bad = novafile_seal::seal_value(&Value::Int(70_000), &s, &stable, &key).unwrap();
    let mut doc = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    *novafile_patch::get_mut(&mut doc, &Path::parse("services[0].pin").unwrap()).unwrap() = bad;
    assert!(matches!(unseal(&doc, &s, &key), Err(Error::Invalid(_))));
}

/// The data key travels wrapped for age recipients in `@seal` lines, and a
/// matching identity unwraps it; another identity does not.
#[test]
fn age_wraps_the_key_in_the_header() {
    let s = schema();
    let me = AgeIdentity::parse(x25519_identity().to_string().expose_secret()).unwrap();
    let other = AgeIdentity::parse(x25519_identity().to_string().expose_secret()).unwrap();
    let rs = me.recipients();
    let recipients: Vec<&dyn Recipient> = rs.iter().map(|r| r as &dyn Recipient).collect();

    let key = DataKey::generate();
    let src = format!("@schema acme.example/ops@1.0.0\n{DOC}");
    let doc = novafile_text::parse_document(&src).unwrap();
    let sealed = seal(&doc.value().unwrap(), &s, &key, false).unwrap();
    let header = with_seal_lines(&src, &wrap_key(&key, &recipients).unwrap());
    let text = novafile_text::render_preserving(&header, &sealed, Profile::Human).unwrap();
    assert!(text.starts_with("@schema acme.example/ops@1.0.0\n@seal age "), "{text}");

    let read = novafile_text::parse_document(&text).unwrap();
    let st = stanzas(&read.directives).unwrap();
    assert_eq!(unwrap_key(&st, &[&me as &dyn Identity]).unwrap(), key);
    assert_eq!(unwrap_key(&st, &[&other as &dyn Identity]), Err(Error::NoKey));
    assert_eq!(unseal(&read.value().unwrap(), &s, &key).unwrap(), doc.value().unwrap());
    assert!("age1qqq".parse::<AgeRecipient>().is_err());
}

/// New identities are post-quantum; a document sealed for one post-quantum and one
/// X25519 recipient opens with either identity, and its labels round-trip whole.
#[test]
fn post_quantum_and_x25519_keys_share_a_document() {
    let s = schema();
    let (pq_text, pq_recipient) = AgeIdentity::generate();
    assert!(
        pq_text.contains("AGE-SECRET-KEY-PQ-1") && pq_recipient.to_string().starts_with("age1pq1"),
        "{pq_text}"
    );
    let pq = AgeIdentity::parse(&pq_text).unwrap();
    let classic = AgeIdentity::parse(x25519_identity().to_string().expose_secret()).unwrap();
    let rs = [pq.recipients(), classic.recipients()].concat();
    let recipients: Vec<&dyn Recipient> = rs.iter().map(|r| r as &dyn Recipient).collect();

    let key = DataKey::generate();
    let src = format!("@schema acme.example/ops@1.0.0\n{DOC}");
    let doc = novafile_text::parse_document(&src).unwrap();
    let sealed = seal(&doc.value().unwrap(), &s, &key, false).unwrap();
    let header = with_seal_lines(&src, &wrap_key(&key, &recipients).unwrap());
    let text = novafile_text::render_preserving(&header, &sealed, Profile::Human).unwrap();

    let read = novafile_text::parse_document(&text).unwrap();
    let st = stanzas(&read.directives).unwrap();
    assert_eq!(st[0].label, pq_recipient.to_string());
    assert!(st[0].short_label().len() < 50 && st[0].short_label().starts_with("age1pq1"));
    assert_eq!(unwrap_key(&st, &[&pq as &dyn Identity]).unwrap(), key);
    assert_eq!(unwrap_key(&st, &[&classic as &dyn Identity]).unwrap(), key);
    assert!(st[0].label.parse::<AgeRecipient>().is_ok());
}

/// Trait objects from other providers plug in: a test provider that "wraps" by XOR.
#[test]
fn custom_providers_plug_in() {
    /// A toy provider.
    struct Xor(u8);
    impl Recipient for Xor {
        fn wrap(&self, key: &DataKey) -> Result<novafile_seal::Stanza, Error> {
            Ok(novafile_seal::Stanza {
                kind: "xor".into(),
                body: key.as_bytes().iter().map(|b| b ^ self.0).collect(),
                label: "test".into(),
                ..novafile_seal::Stanza::default()
            })
        }
    }
    impl Identity for Xor {
        fn unwrap(&self, s: &novafile_seal::Stanza) -> Result<Option<DataKey>, Error> {
            if s.kind != "xor" {
                return Ok(None);
            }

            DataKey::from_bytes(&s.body.iter().map(|b| b ^ self.0).collect::<Vec<_>>()).map(Some)
        }
    }

    let key = DataKey::generate();
    let st = wrap_key(&key, &[&Xor(7)]).unwrap();
    let round = novafile_seal::Stanza::parse(&st[0].to_arg()).unwrap();
    assert_eq!(round, st[0]);
    assert_eq!(unwrap_key(&[round], &[&Xor(7)]).unwrap(), key);
}

/// Resealing an edited document keeps the ciphertexts of unchanged values and seals
/// only the changed one.
#[test]
fn reseal_changes_only_edited_values() {
    let (s, key) = (schema(), DataKey::generate());
    let sealed = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    let mut clear = unseal(&sealed, &s, &key).unwrap();
    *novafile_patch::get_mut(&mut clear, &Path::parse("services[1].db_url").unwrap()).unwrap() = Value::String("https://new/".into());
    let next = novafile_seal::reseal(&sealed, &clear, &s, &key, false).unwrap();
    assert_eq!(at(&next, "services[0].db_url"), at(&sealed, "services[0].db_url"));
    assert_eq!(at(&next, "tokens"), at(&sealed, "tokens"));
    assert_ne!(at(&next, "services[1].db_url"), at(&sealed, "services[1].db_url"));
    assert_eq!(unseal(&next, &s, &key).unwrap(), clear);
}

/// A schema where a `@secret` field sits inside a `@personal` record.
const NESTED: &str = "@root Doc
record Owner @personal:
  name: string
  token: string @secret
record Doc:
  owner: Owner
  either?: string @secret | int
  maybe?: string? @secret
";

/// Without `personal`, the secret inside the personal record is still sealed; with it,
/// the record is sealed whole, and the inner seal opens in a second round.
#[test]
fn secrets_in_personal_records_are_sealed() {
    let s = parse_schema(NESTED).unwrap();
    let key = DataKey::generate();
    let doc = novafile_text::parse("owner: {name: Ada, token: s3cr3t}\nmaybe: null\n").unwrap();
    let once = seal(&doc, &s, &key, false).unwrap();
    assert!(at(&once, "owner.token").as_sealed().is_some(), "{once:?}");
    assert_eq!(at(&once, "owner.name"), &Value::String("Ada".into()));
    assert_eq!(at(&once, "maybe"), &Value::Null, "null is not sealed");
    assert_eq!(novafile_seal::clear_places(&once, &s, false).unwrap(), Vec::<Path>::new());

    let twice = seal(&once, &s, &key, true).unwrap();
    assert!(at(&twice, "owner").as_sealed().is_some());
    assert_eq!(unseal(&twice, &s, &key).unwrap(), doc);
}

/// A sealed value that the classified member of a union took, but that opens to a
/// value of the unclassified member, is rejected.
#[test]
fn union_values_must_stay_classified() {
    let s = parse_schema(NESTED).unwrap();
    let key = DataKey::generate();
    let int = novafile_seal::seal_value(&Value::Int(5), &s, &Path::parse("either").unwrap(), &key).unwrap();
    let mut doc = novafile_text::parse("owner: {name: Ada, token: t}\n").unwrap();
    doc.as_record_mut().unwrap().set("either", int);
    // The clear token is not the point here.
    assert!(matches!(novafile_seal::unseal_allowing_clear(&doc, &s, &key), Err(Error::Unplaced(p)) if p == "either"));
}

/// `@seal` lines carry the mechanism's parameters, which round-trip and are checked.
#[test]
fn stanza_parameters() {
    let st = novafile_seal::Stanza::parse("argon2id(m=65536, t=3,p=4,salt=c2FsdA==) AQID label text").unwrap();
    assert_eq!(st.kind, "argon2id");
    assert_eq!(st.param("salt"), Some("c2FsdA=="));
    assert_eq!(st.label, "label text");
    assert_eq!(st.to_arg(), "argon2id(m=65536,t=3,p=4,salt=c2FsdA==) AQID label text");
    assert_eq!(novafile_seal::Stanza::parse(&st.to_arg()).unwrap(), st);
    assert_eq!(novafile_seal::Stanza::parse("age AQID").unwrap().params, Vec::<(String, String)>::new());
    for bad in [
        "psk(id) AQID",
        "psk(id=a,id=b) AQID",
        "psk(id=a AQID",
        "psk(id=a)AQID",
        "Age AQID",
        "psk(ID=a) AQID",
    ] {
        assert!(matches!(novafile_seal::Stanza::parse(bad), Err(Error::Format(_))), "{bad}");
    }
}

/// A payload of an unknown cipher suite is refused by number.
#[test]
fn unknown_suites_are_named() {
    let s = schema();
    let e = novafile_seal::unseal_value(&[7, 0, 0], &s, &Path::parse("services[*].db_url").unwrap(), &DataKey::generate());
    assert!(matches!(&e, Err(Error::Format(m)) if m.contains("cipher suite 7")), "{e:?}");
}

/// A pre-shared key wraps the data key under its id; another key with the same id,
/// a changed parameter, or a parameter on an age line fails.
#[test]
fn psk_provider() {
    use novafile_seal::PskKey;
    let psk = PskKey::new("deploy-2026", &[9; 32]).unwrap();
    let key = DataKey::generate();
    let st = psk.wrap(&key).unwrap();
    assert_eq!(st.mechanism(), "psk(id=deploy-2026)");
    let line = novafile_seal::Stanza::parse(&st.to_arg()).unwrap();
    assert_eq!(unwrap_key(std::slice::from_ref(&line), &[&psk as &dyn Identity]).unwrap(), key);

    let other = PskKey::new("deploy-2026", &[8; 32]).unwrap();
    assert!(unwrap_key(std::slice::from_ref(&line), &[&other as &dyn Identity]).is_err());
    let unrelated = PskKey::new("ci", &[9; 32]).unwrap();
    assert!(matches!(
        unwrap_key(std::slice::from_ref(&line), &[&unrelated as &dyn Identity]),
        Err(Error::NoKey)
    ));

    let mut changed = line.clone();
    changed.params.push(("v".into(), "2".into()));
    assert!(matches!(psk.unwrap(&changed), Err(Error::Format(_))));

    let (text, recipient) = AgeIdentity::generate();
    let mut age = recipient.wrap(&key).unwrap();
    age.params.push(("x".into(), "1".into()));
    assert!(matches!(AgeIdentity::parse(&text).unwrap().unwrap(&age), Err(Error::Format(_))));
}

/// A passphrase wraps the data key with Argon2id; another passphrase, a lowered cost
/// or a changed salt fails.
#[cfg(feature = "passphrase")]
#[test]
fn passphrase_provider() {
    use novafile_seal::PassphraseKey;
    let pass = PassphraseKey::new("correct horse battery staple").unwrap();
    let key = DataKey::generate();
    let st = pass.wrap(&key).unwrap();
    assert!(st.to_arg().starts_with("argon2id(m=65536,t=3,p=4,salt="), "{}", st.to_arg());
    let line = novafile_seal::Stanza::parse(&st.to_arg()).unwrap();
    assert_eq!(unwrap_key(std::slice::from_ref(&line), &[&pass as &dyn Identity]).unwrap(), key);

    let wrong = PassphraseKey::new("wrong").unwrap();
    assert!(matches!(wrong.unwrap(&line), Err(Error::Provider(_))));

    let with = |name: &str, value: &str| {
        let mut s = line.clone();
        s.params.iter_mut().find(|(k, _)| k == name).unwrap().1 = value.into();
        s
    };
    // Below the minimum: refused before any work. Within limits but changed: does not unwrap.
    assert!(matches!(pass.unwrap(&with("m", "1024")), Err(Error::Format(_))));
    assert!(matches!(pass.unwrap(&with("m", "99999999")), Err(Error::Format(_))));
    assert!(matches!(pass.unwrap(&with("t", "2")), Err(Error::Provider(_))));
    assert!(matches!(pass.unwrap(&with("salt", "AAAAAAAAAAAAAAAAAAAAAA==")), Err(Error::Provider(_))));
    assert!(matches!(pass.unwrap(&with("salt", "AAAA")), Err(Error::Format(_))));
    assert!(PassphraseKey::new("").is_err());
}

/// Readers refuse a clear value where a sealed document seals values: a writer without
/// the key could have swapped a token. Editors may still open it, to seal it.
#[test]
fn clear_values_in_sealed_documents_are_refused() {
    let s = schema();
    let key = DataKey::generate();
    let sealed = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    let mut forged = sealed.clone();
    *novafile_patch::get_mut(&mut forged, &Path::parse("services[0].db_url").unwrap()).unwrap() = Value::String("attacker".into());
    assert!(matches!(unseal(&forged, &s, &key), Err(Error::Clear(p)) if p == ["services[0].db_url"]));
    assert!(novafile_seal::unseal_allowing_clear(&forged, &s, &key).is_ok());
    assert!(unseal(&sealed, &s, &key).is_ok());
}

/// A stanza that fails does not hide one that works; errors show only if none does.
#[test]
fn failing_stanzas_do_not_block_others() {
    use novafile_seal::PskKey;
    let key = DataKey::generate();
    let psk = PskKey::new("ci", &[1; 32]).unwrap();
    let good = psk.wrap(&key).unwrap();
    let junk = novafile_seal::Stanza::parse("psk(id=ci) AAAA").unwrap();
    let ids = [&psk as &dyn Identity];
    assert_eq!(novafile_seal::unwrap_key_at(&[junk.clone(), good], &ids).unwrap(), (key, 1));
    assert!(matches!(unwrap_key(&[junk], &ids), Err(Error::Format(_))));
    assert!(matches!(unwrap_key(&[], &ids), Err(Error::NoKey)));
}

/// A document with sealed values but no `@seal` lines gets no new key; key ids are
/// stable per key and differ between keys.
#[test]
fn lost_keys_are_not_replaced() {
    let s = schema();
    let key = DataKey::generate();
    let sealed = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    let src = novafile_text::render_preserving(DOC, &sealed, novafile_text::Profile::Human).unwrap();
    let doc = novafile_seal::Document::parse(&src).unwrap();
    let (_, recipient) = AgeIdentity::generate();
    assert!(matches!(doc.key_or_new(&[], &[&recipient as &dyn Recipient]), Err(Error::KeyLost)));
    assert_eq!(key.id(), key.id());
    assert_ne!(key.id(), DataKey::generate().id());
    assert!(key.id().starts_with("k:") && key.id().len() == 18);
}

/// Setting a value at a path that reaches nothing does not repeat the value.
#[test]
fn set_errors_do_not_repeat_the_value() {
    let s = schema();
    let key = DataKey::generate();
    let sealed = seal(&novafile_text::parse(DOC).unwrap(), &s, &key, false).unwrap();
    let src = novafile_text::render_preserving(DOC, &sealed, novafile_text::Profile::Human).unwrap();
    let doc = novafile_seal::Document::parse(&src).unwrap();
    let e = doc
        .set(&s, &key, &Path::parse("services[id=nope].db_url").unwrap(), Value::String("hunter2".into()))
        .unwrap_err();
    assert!(!e.to_string().contains("hunter2"), "{e}");
}

/// A new age X25519 identity, the kind `@seal age` lines use (deprecated in age 0.13).
#[expect(deprecated, reason = "the `age` stanza kind is X25519")]
fn x25519_identity() -> age::x25519::Identity {
    age::x25519::Identity::generate()
}
