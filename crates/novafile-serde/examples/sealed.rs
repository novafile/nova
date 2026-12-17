//! Sealed values (proposal 0012) from both sides: a tool seals the `@secret` values of
//! `examples/sealed/app.nova` for a recipient, and the application deserializes the
//! sealed text into typed structs with one call. The key is made for this run.
//!
//! ```text
//! cargo run -p novafile-serde --example sealed --features seal
//! ```
//!
//! In a real application the identity comes from the environment or a secret mount,
//! never from the repository: `AgeIdentity::parse(&std::env::var("NOVA_IDENTITY")?)`.

use novafile_seal::{AgeIdentity, DataKey, Identity, Recipient};
use serde::Deserialize;

/// The application's view of `record App`; secrets arrive in clear and typed.
#[derive(Debug, Deserialize)]
#[expect(dead_code, reason = "the example only prints the configuration")]
struct App {
    /// The service name.
    name: String,
    /// The database connection; the password is sealed in the file.
    db: Db,
    /// Upstream services, each with a sealed token.
    services: Vec<Service>,
}

/// `record Db` of the schema.
#[derive(Debug, Deserialize)]
#[expect(dead_code, reason = "the example only prints the configuration")]
struct Db {
    /// The connection URL, in clear.
    url: String,
    /// `@secret`: sealed in the file.
    password: String,
}

/// `record Service` of the schema.
#[derive(Debug, Deserialize)]
#[expect(dead_code, reason = "the example only prints the configuration")]
struct Service {
    /// The `@key` that binds the sealed values to this service.
    id: String,
    /// `@secret`: sealed in the file.
    api_token: String,
    /// `@secret` and a `u16`: sealed, and an int again after unsealing.
    pin: Option<u16>,
}

/// The schema and the clear document of the example.
const SCHEMA: &str = include_str!("../../../examples/sealed/app.novs");
/// The document before sealing.
const CLEAR: &str = include_str!("../../../examples/sealed/app.nova");

fn main() {
    let schema = novafile_schema::parse_schema(SCHEMA).unwrap_or_else(|e| fail("app.novs", e));

    // The identity of whoever may read the secrets: a developer, a deploy machine.
    let (identity_file, recipient) = AgeIdentity::generate();
    let identity = AgeIdentity::parse(&identity_file).unwrap_or_else(|e| fail("identity", e));

    // Sealing, as `nvf seal` does it: one data key for the document, wrapped for each
    // recipient in a `@seal` line; each `@secret` value encrypted under it, in place.
    let key = DataKey::generate();
    let stanza = recipient.wrap(&key).unwrap_or_else(|e| fail("wrap", e));
    let clear = novafile_text::parse(CLEAR).unwrap_or_else(|e| fail("app.nova", e));
    let sealed = novafile_seal::seal(&clear, &schema, &key, false).unwrap_or_else(|e| fail("seal", e));
    let header = novafile_seal::with_seal_lines(CLEAR, &[stanza]);
    let text = novafile_text::render_preserving(&header, &sealed, novafile_text::Profile::Human).unwrap_or_else(|e| fail("render", e));
    println!("--- app.nova as committed ---\n{text}");
    for secret in ["correct-horse-battery-staple", "sk_test_not_a_real_token", "4711"] {
        assert!(!text.contains(secret), "{secret} is in clear");
    }

    // The application: unwrap the key with its identity, unseal, validate against the
    // schema and deserialize, in one call. A wrong identity or a moved ciphertext fails.
    let app: App = novafile_serde::from_str_with_schema_unseal(&text, &schema, &[&identity as &dyn Identity]).unwrap_or_else(|e| fail("unseal", e));
    println!("--- what the application sees ---\n{app:#?}");

    let stranger = AgeIdentity::parse(&AgeIdentity::generate().0).unwrap_or_else(|e| fail("identity", e));
    let denied = novafile_serde::from_str_with_schema_unseal::<App>(&text, &schema, &[&stranger as &dyn Identity]);
    println!(
        "--- another identity ---\n{}",
        denied.err().map_or_else(|| "unsealed?!".to_owned(), |e| e.to_string())
    );
}

/// Report an error in `what` and exit.
fn fail(what: &str, e: impl std::fmt::Display) -> ! {
    eprintln!("{what}: {e}");
    std::process::exit(1)
}
