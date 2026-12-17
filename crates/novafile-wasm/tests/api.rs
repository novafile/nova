//! Native tests of the exports. They call the Rust functions directly; no JavaScript runs.

use novafile_wasm::{Error, ErrorKind, decode, diff, encode, format, from_json, get, patch, revision, to_json, validate};

/// A small document with one service.
const DOC: &str = "# fleet\nservices:\n  - id: api\n    replicas: 5\n";

/// A schema with one required and one defaulted field.
const SCHEMA: &str = "@schema demo@1.0.0\n@root Doc\nrecord Doc:\n  name: string\n  port?: int = 80\n";

/// Asserts the kind and the argument of an error, and returns it for more checks.
fn expect_err<T: std::fmt::Debug>(result: Result<T, Error>, kind: ErrorKind, input: &str) -> Error {
    let e = result.unwrap_err();
    assert_eq!((e.kind, e.input), (kind, input), "{e:?}");
    e
}

/// Formatting keeps comments, defaults to the human profile and rejects an unknown profile.
#[test]
fn format_keeps_comments() {
    assert!(format(DOC, Some("human".into())).unwrap().starts_with("# fleet\n"));
    assert_eq!(format(DOC, None).unwrap(), format(DOC, Some("human".into())).unwrap());
    let e = expect_err(format(DOC, Some("pretty".into())), ErrorKind::Argument, "profile");
    assert!(e.message.contains("unknown profile"));
}

/// A syntax error reports its argument, line and column.
#[test]
fn syntax_errors_have_a_position() {
    let e = expect_err(revision("a: 1\nb: [\n"), ErrorKind::Syntax, "src");
    assert_eq!(e.line, Some(3));
    assert!(e.col.is_some());
    expect_err(diff("a: 1\n", "b: [\n"), ErrorKind::Syntax, "b");
    expect_err(from_json("{", None), ErrorKind::Syntax, "json");
    expect_err(revision("@template\na: 1\n"), ErrorKind::Syntax, "src");
}

/// JSON converts both ways, and strict mode lists each loss with its path.
#[test]
fn json_round_trip() {
    let json = to_json(DOC, false, true).unwrap();
    assert_eq!(json, r#"{"services":[{"id":"api","replicas":5}]}"#);
    assert_eq!(revision(&from_json(&json, None).unwrap()), revision(DOC));
    assert!(to_json("ratio: 1/3\n", false, false).is_ok());

    let e = expect_err(to_json("ratio: 1/3\n", false, true), ErrorKind::Lossy, "src");
    assert_eq!(e.issues.len(), 1);
    assert_eq!(e.issues[0].path, "ratio");
    assert!(e.message.starts_with(".ratio: "), "{e:?}");
    let e = expect_err(to_json("a:\n  - x: 1/3\n", false, true), ErrorKind::Lossy, "src");
    assert_eq!(e.issues[0].path, "a[0].x");
    assert!(e.message.contains("rational"));
}

/// A query returns the value with its revision header; a bad query is a query error.
#[test]
fn get_answers_query() {
    let answer = get(DOC, "services[id=api].replicas", None).unwrap();
    assert!(answer.contains(&format!("@revision {}", revision(DOC).unwrap())));
    assert!(answer.trim_end().ends_with('5'));
    expect_err(get(DOC, "services[id=web]", None), ErrorKind::Query, "query");
    expect_err(get("a: [", "a", None), ErrorKind::Syntax, "src");
}

/// A diff applied as a patch turns the first document into the second.
#[test]
fn diff_then_patch() {
    let target = DOC.replace("replicas: 5", "replicas: 7");
    let p = diff(DOC, &target).unwrap();
    let patched = patch(DOC, &p, None).unwrap();
    assert_eq!(revision(&patched), revision(&target));
    assert!(patched.starts_with("# fleet\n"));
}

/// Patch errors name the argument at fault, with the line of the patch where known.
#[test]
fn patch_errors() {
    expect_err(patch("a: [\n", "@patch\n= a: 1\n", None), ErrorKind::Syntax, "src");
    expect_err(patch("@template\na: 1\n", "@patch\n= a: 2\n", None), ErrorKind::Syntax, "src");
    let e = expect_err(patch("a: 1\n", "@patch\n= a 1\n", None), ErrorKind::Syntax, "patch");
    assert_eq!(e.line, Some(2));

    let stale = "@patch\n@base sha256:0000000000000000\n= a: 2\n";
    expect_err(patch("a: 1\n", stale, None), ErrorKind::Conflict, "patch");
    let e = expect_err(patch("a: 1\n", "@patch\n? a: 2\n", None), ErrorKind::Conflict, "patch");
    assert_eq!(e.line, Some(2));
}

/// Validation fills defaults and reports structured issues, also through a patch.
#[test]
fn validate_against_schema() {
    assert!(validate("name: web\n", SCHEMA, None).unwrap().contains("port: 80"));

    let e = expect_err(validate("port: 1\n", SCHEMA, None), ErrorKind::Invalid, "src");
    assert_eq!(e.issues.len(), 1);
    assert!(e.issues[0].message.contains("missing required field"), "{e:?}");

    let e = expect_err(patch("name: web\n", "@patch\n- name\n", Some(SCHEMA.into())), ErrorKind::Invalid, "src");
    assert!(e.message.contains("missing required field"));
    assert!(e.issues[0].message.contains("missing required field"), "{e:?}");

    let nested = "@root D\nrecord I:\n  n: string\nrecord D:\n  a: list<I>\n";
    let e = expect_err(validate("a:\n  - n: 1\n", nested, None), ErrorKind::Invalid, "src");
    assert_eq!(e.issues[0].path, "a[0].n");

    let e = expect_err(validate("a: 1\n", "@root Doc\nrecord Doc\n  x: int\n", None), ErrorKind::Schema, "schema");
    assert!(e.line.is_some());
}

/// A document or patch that names another schema is refused.
#[test]
fn schema_reference_must_match() {
    let schema = "@schema demo@1.0.0\n@root Doc\nrecord Doc:\n  name: string\n";
    assert!(validate("@schema demo@1.0.0\nname: web\n", schema, None).is_ok());
    expect_err(validate("@schema billing@2.0.0\nname: web\n", schema, None), ErrorKind::Reference, "src");
    let wrong = patch("name: web\n", "@patch billing@2.0.0\n= name: api\n", Some(schema.into()));
    expect_err(wrong, ErrorKind::Reference, "patch");
    assert!(patch("name: web\n", "@patch demo@1.0.0\n= name: api\n", Some(schema.into())).is_ok());
}

/// A binary frame decodes to the same value and keeps the schema reference.
#[test]
fn binary_round_trip() {
    let src = "@schema demo@1.0.0\na: 1\n";
    for canonical in [false, true] {
        let text = decode(&encode(src, canonical).unwrap(), None).unwrap();
        assert!(text.starts_with("@schema demo@1.0.0\n"));
        assert_eq!(revision(&text), revision(src));
    }

    expect_err(decode(b"nope", None), ErrorKind::Frame, "bytes");
    let mut trailing = encode(src, false).unwrap();
    trailing.push(0);
    let e = expect_err(decode(&trailing, None), ErrorKind::Frame, "bytes");
    assert!(e.message.contains("trailing bytes"));
}
