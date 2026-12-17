//! Deserializing sealed documents (proposal 0012).
#![cfg(feature = "seal")]

use novafile_seal::{DataKey, Identity, Stanza};

/// The configuration of the test.
#[derive(facet::Facet, Debug, PartialEq)]
struct App {
    /// A plain field.
    name: String,
    /// A typed secret.
    pin: u16,
}

/// A provider that hands out one fixed key, as a KMS would after unwrapping.
struct Fixed(DataKey);

impl Identity for Fixed {
    fn unwrap(&self, s: &Stanza) -> Result<Option<DataKey>, novafile_seal::Error> {
        Ok((s.kind == "fixed").then(|| self.0.clone()))
    }
}

/// One call loads a sealed document into typed fields with any provider.
#[test]
fn sealed_document_deserializes_typed() {
    let schema = novafile_schema::parse_schema("@root App\nrecord App:\n  name: string\n  pin: u16 @secret\n").unwrap();
    let key = DataKey::generate();
    let sealed = novafile_seal::seal(&novafile_text::parse("name: demo\npin: 4711\n").unwrap(), &schema, &key, false).unwrap();
    let st = Stanza {
        kind: "fixed".into(),
        body: vec![],
        label: String::new(),
        ..Stanza::default()
    };
    let src = novafile_seal::with_seal_lines("name: demo\npin: 0\n", &[st]);
    let text = novafile_text::render_preserving(&src, &sealed, novafile_text::Profile::Human).unwrap();
    let app: App = novafile_facet::from_str_with_schema_unseal(&text, &schema, &[&Fixed(key) as &dyn Identity]).unwrap();
    assert_eq!(
        app,
        App {
            name: "demo".into(),
            pin: 4711
        }
    );
}
