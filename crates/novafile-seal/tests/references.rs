//! `@file` and `@env` references (proposal 0013).

use novafile_schema::{Schema, parse_schema};
use novafile_seal::{DataKey, Error, Sources, resolve_references, seal, unseal};
use novafile_text::Path;
use novafile_value::{Reference, Value};

/// Secrets in a keyed list, a typed secret, a plain port and a note.
const SCHEMA: &str = "@schema acme.example/app@1.0.0
@root App

record Service:
  id: string @key
  password: string @secret
  pin?: u16 @secret

record App:
  port: u16
  note?: string
  services: list<Service>
  tags?: set<string>
  names?: map<string, string>
  either?: string | int
";

/// The schema of the tests.
fn schema() -> Schema {
    parse_schema(SCHEMA).unwrap()
}

/// The value at `path` in `v`.
fn at<'v>(v: &'v Value, path: &str) -> &'v Value {
    Path::parse(path).unwrap().get(v).unwrap()
}

/// Text fetched for a reference becomes a value of the type at its place: a `u16`
/// gets an int, a `string` keeps digits as text; one trailing newline goes.
#[test]
fn fetched_text_takes_the_type_of_its_place() {
    let s = schema();
    let doc = novafile_text::parse(
        "port: @env(\"PORT\")\nnote: @env(\"NOTE\")\nservices:\n  - id: api\n    password: @file(\"api/password\")\n    pin: @file(\"api-pin\")\n",
    )
    .unwrap();
    s.validate(&doc).unwrap();
    let out = resolve_references(&doc, Some(&s), &mut |r| {
        Ok(match r {
            Reference::Env("PORT") => "8080\n",
            Reference::Env(_) => "hello world",
            Reference::File("api/password") => "12345\n",
            Reference::File(_) => "4711\r\n",
        }
        .to_owned())
    })
    .unwrap();
    assert_eq!(at(&out, "port"), &Value::Int(8080));
    assert_eq!(at(&out, "note"), &Value::String("hello world".into()));
    assert_eq!(at(&out, "services[0].password"), &Value::String("12345".into()));
    assert_eq!(at(&out, "services[0].pin"), &Value::Int(4711));
    s.resolve(&out).unwrap();
}

/// Errors name the reference and why, never what was fetched; nova's own keys and
/// text of the wrong type are refused.
#[test]
fn reference_errors_name_the_reference_only() {
    let s = schema();
    let doc = novafile_text::parse("port: @env(\"PORT\")\nservices: []\n").unwrap();
    let e = resolve_references(&doc, Some(&s), &mut |_| Err("is not set".into())).unwrap_err();
    assert!(matches!(&e, Error::Reference(m) if m == "@env(\"PORT\") at port: is not set"), "{e}");

    // Text of the wrong type fails resolution, which does not show a classified value.
    let pin = novafile_text::parse("port: 1\nservices:\n  - id: api\n    password: x\n    pin: @file(\"pin\")\n").unwrap();
    let out = resolve_references(&pin, Some(&s), &mut |_| Ok("hunter2".into())).unwrap();
    let issues = s.resolve(&out).unwrap_err();
    assert!(issues.iter().all(|i| !i.to_string().contains("hunter2")), "{issues:?}");

    let own = novafile_text::parse("note: @env(\"NOVA_IDENTITY\")\nport: 1\nservices: []\n").unwrap();
    let e = resolve_references(&own, Some(&s), &mut |_| Ok("AGE-SECRET-KEY-1X".into())).unwrap_err();
    assert!(e.to_string().contains("nova's own keys") && !e.to_string().contains("AGE-SECRET"), "{e}");
}

/// `@file` stands only where the schema classifies; `@env` anywhere; neither in keys.
#[test]
fn schemas_place_references() {
    let s = schema();
    let ok = |t: &str| s.validate(&novafile_text::parse(t).unwrap());
    assert!(ok("port: @env(\"PORT\")\nservices: []\n").is_ok());
    let e = ok("port: 1\nnote: @file(\"note\")\nservices: []\n").unwrap_err();
    assert!(e.iter().any(|i| i.to_string().contains("@file reference")), "{e:?}");
    let e = ok("port: 1\nservices:\n  - id: @env(\"ID\")\n    password: x\n").unwrap_err();
    assert!(e.iter().any(|i| i.to_string().contains("@key fields")), "{e:?}");
    let e = ok("port: 1\nservices: []\ntags: [@env(\"TAG\")]\n").unwrap_err();
    assert!(e.iter().any(|i| i.to_string().contains("set elements")), "{e:?}");
    assert!(novafile_text::parse("p: @file(\"/etc/passwd\")\n").is_err());
    assert!(novafile_text::parse("p: @file(\"a/../b\")\n").is_err());
    assert!(novafile_text::parse("p: @env(\"1X\")\n").is_err());
}

/// Sealing leaves references as they are, and strict unsealing does not count them as
/// clear secrets.
#[test]
fn sealing_skips_references() {
    let (s, key) = (schema(), DataKey::generate());
    let doc = novafile_text::parse("port: 1\nservices:\n  - id: api\n    password: @file(\"api/password\")\n    pin: 4711\n").unwrap();
    let sealed = seal(&doc, &s, &key, false).unwrap();
    assert_eq!(at(&sealed, "services[0].password"), at(&doc, "services[0].password"));
    assert!(at(&sealed, "services[0].pin").as_sealed().is_some());
    assert_eq!(unseal(&sealed, &s, &key).unwrap(), doc);
}

/// Files resolve through symlinks inside the secrets directory, as Kubernetes mounts
/// them (`key -> ..data/key`, `..data -> ..2026_…`), but not out of it.
#[cfg(unix)]
#[test]
fn files_stay_inside_the_secrets_directory() {
    use std::os::unix::fs::symlink;
    let base = std::env::temp_dir().join(format!("nova-refs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("secrets");
    std::fs::create_dir_all(root.join("..2026_01_01")).unwrap();
    std::fs::write(root.join("..2026_01_01/password"), "s3cret\n").unwrap();
    symlink("..2026_01_01", root.join("..data")).unwrap();
    symlink("..data/password", root.join("password")).unwrap();
    std::fs::write(base.join("outside"), "nope").unwrap();
    symlink("../outside", root.join("escape")).unwrap();

    let sources = Sources {
        secrets_dir: Some(&root),
        ..Sources::default()
    };
    assert_eq!(sources.fetch(Reference::File("password")).unwrap(), "s3cret\n");
    assert!(sources.fetch(Reference::File("escape")).unwrap_err().contains("out of the secrets directory"));
    assert!(sources.fetch(Reference::File("missing")).is_err());
    assert!(Sources::default().fetch(Reference::File("password")).is_err());
    assert!(
        Sources::default()
            .fetch(Reference::Env("HOME"))
            .unwrap_err()
            .contains("does not read the environment")
    );
    std::fs::remove_dir_all(&base).unwrap();
}

/// Placement is checked before anything is fetched: an `@file` on a plain field or an
/// `@env` in an `@key` field fails without a read.
#[test]
fn placement_is_checked_before_fetching() {
    let s = schema();
    for text in [
        "port: 1\nnote: @file(\"api-db\")\nservices: []\n",
        "port: 1\nservices:\n  - id: @env(\"ID\")\n    password: x\n",
        // An invalid document reads nothing, not even for a well-placed reference.
        "port: nope\nservices:\n  - id: a\n    password: @file(\"pw\")\n",
        "port: 1\nservices: []\nextra: @file(\"api-db\")\n",
    ] {
        let doc = novafile_text::parse(text).unwrap();
        let mut fetched = false;
        let e = resolve_references(&doc, Some(&s), &mut |_| {
            fetched = true;
            Ok("TOPSECRET".into())
        })
        .unwrap_err();
        assert!(!fetched && matches!(e, Error::Reference(_)), "{text}: {e}");
    }
}

/// Fetched text is a value: text that reads as a reference or a sealed value is
/// refused. In a map of strings and in a union, digits keep the type of their place.
#[test]
fn fetched_text_is_only_a_value() {
    let s = schema();
    let doc = novafile_text::parse("port: @env(\"PORT\")\nservices: []\n").unwrap();
    for text in ["@env(\"OTHER\")", "@sealed(\"AQID\")"] {
        let e = resolve_references(&doc, Some(&s), &mut |_| Ok(text.into())).unwrap_err();
        assert!(e.to_string().contains("itself a reference"), "{e}");
    }

    let doc = novafile_text::parse("port: 1\nservices: []\nnames: {a: @env(\"A\")}\neither: @env(\"E\")\n").unwrap();
    let out = resolve_references(&doc, Some(&s), &mut |_| Ok("12345".into())).unwrap();
    assert_eq!(at(&out, "names.a"), &Value::String("12345".into()));
    assert_eq!(at(&out, "either"), &Value::Int(12345));
    s.resolve(&out).unwrap();
}

/// Text that reads as a string stays as fetched: a `#` or quotes in a secret are not
/// NOVA syntax there.
#[test]
fn fetched_text_keeps_comment_marks_and_quotes() {
    let s = schema();
    let doc = novafile_text::parse("port: 1\nservices: []\neither: @env(\"E\")\n").unwrap();
    for text in ["abc #def", "\"quoted\""] {
        let out = resolve_references(&doc, Some(&s), &mut |_| Ok(text.into())).unwrap();
        assert_eq!(at(&out, "either"), &Value::String(text.into()));
    }

    assert_eq!(novafile_seal::references(&doc), [novafile_value::Reference::Env("E")],);
}
