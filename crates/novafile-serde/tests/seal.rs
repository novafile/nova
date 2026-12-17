//! Deserializing sealed documents (proposal 0012).
#![cfg(feature = "seal")]

use novafile_seal::{AgeIdentity, DataKey, Identity, Recipient};

/// The configuration of the test.
#[derive(serde::Deserialize, Debug, PartialEq)]
struct App {
    /// A plain field.
    name: String,
    /// A typed secret: an int in clear, a `@sealed` value in the file.
    pin: u16,
}

/// One call loads a sealed document into typed fields; a wrong identity fails.
#[test]
fn sealed_document_deserializes_typed() {
    use age::secrecy::ExposeSecret as _;
    let schema = novafile_schema::parse_schema("@schema demo.test/app@1.0.0\n@root App\nrecord App:\n  name: string\n  pin: u16 @secret\n").unwrap();
    let id = AgeIdentity::parse(x25519_identity().to_string().expose_secret()).unwrap();
    let key = DataKey::generate();
    let st = id.recipients()[0].wrap(&key).unwrap();
    let clear = novafile_text::parse("name: demo\npin: 4711\n").unwrap();
    let sealed = novafile_seal::seal(&clear, &schema, &key, false).unwrap();
    let src = novafile_seal::with_seal_lines("@schema demo.test/app@1.0.0\nname: demo\npin: 0\n", &[st]);
    let text = novafile_text::render_preserving(&src, &sealed, novafile_text::Profile::Human).unwrap();
    assert!(!text.contains("4711"));

    let app: App = novafile_serde::from_str_with_schema_unseal(&text, &schema, &[&id as &dyn Identity]).unwrap();
    assert_eq!(
        app,
        App {
            name: "demo".into(),
            pin: 4711
        }
    );
    assert!(novafile_serde::from_str_with_schema_unseal::<App>(&text, &schema, &[]).is_err());

    // The only sealed value replaced by a clear one: the @seal line still says sealed.
    let forged: String = text
        .lines()
        .map(|l| if l.starts_with("pin:") { "pin: 1\n".to_owned() } else { format!("{l}\n") })
        .collect();
    assert!(!forged.contains("@sealed("));
    let e = novafile_serde::from_str_with_schema_unseal::<App>(&forged, &schema, &[&id as &dyn Identity]).unwrap_err();
    assert!(e.to_string().contains("clear value"), "{e}");
}

/// A new age X25519 identity, the kind `@seal age` lines use (deprecated in age 0.13).
#[expect(deprecated, reason = "the `age` stanza kind is X25519")]
fn x25519_identity() -> age::x25519::Identity {
    age::x25519::Identity::generate()
}

/// The configuration of the references test.
#[derive(serde::Deserialize, Debug, PartialEq)]
struct Service {
    /// From the environment.
    name: String,
    /// From a file in the secrets directory, typed.
    pin: u16,
}

/// `from_str_with_sources` fetches `@env` and `@file` values; the plain loader says how.
#[test]
fn references_load_from_the_sources_given() {
    let schema = novafile_schema::parse_schema("@schema demo.test/svc@1.0.0\n@root Service\nrecord Service:\n  name: string\n  pin: u16 @secret\n").unwrap();
    let dir = std::env::temp_dir().join(format!("nova-serde-refs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pin"), "4711\n").unwrap();
    // Cargo sets CARGO_PKG_NAME for test runs.
    let text = "@schema demo.test/svc@1.0.0\nname: @env(\"CARGO_PKG_NAME\")\npin: @file(\"pin\")\n";

    let sources = novafile_seal::Sources {
        secrets_dir: Some(&dir),
        environment: true,
        ..novafile_seal::Sources::default()
    };
    let svc: Service = novafile_serde::from_str_with_sources(text, &schema, &sources).unwrap();
    assert_eq!(
        svc,
        Service {
            name: "novafile-serde".into(),
            pin: 4711
        }
    );

    // A plain field cannot read a file: refused before the read.
    let plain = "@schema demo.test/svc@1.0.0\nname: @file(\"pin\")\npin: 1\n";
    let e = novafile_serde::from_str_with_sources::<Service>(plain, &schema, &sources).unwrap_err();
    assert!(e.to_string().contains("not classified") && !e.to_string().contains("4711"), "{e}");

    let e = novafile_serde::from_str_with_schema::<Service>(text, &schema).unwrap_err();
    assert!(e.to_string().contains("from_str_with_sources"), "{e}");
    let e = novafile_serde::from_str_with_schema_unseal::<Service>(text, &schema, &[]).unwrap_err();
    assert!(e.to_string().contains("does not read the environment"), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}
