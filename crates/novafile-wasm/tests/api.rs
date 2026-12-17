//! Native tests of the exports. They call the Rust functions directly; no JavaScript runs.

use novafile_wasm::{decode, diff, encode, format, from_json, get, patch, revision, to_json, validate};

/// A small document with one service.
const DOC: &str = "# fleet\nservices:\n  - id: api\n    replicas: 5\n";

/// Formatting keeps comments and rejects an unknown profile.
#[test]
fn format_keeps_comments() {
    assert!(format(DOC, "human").unwrap().starts_with("# fleet\n"));
    assert!(format(DOC, "pretty").unwrap_err().0.contains("unknown profile"));
}

/// JSON converts both ways, and strict mode refuses a lossy conversion.
#[test]
fn json_round_trip() {
    let json = to_json(DOC, false, true).unwrap();
    assert_eq!(json, r#"{"services":[{"id":"api","replicas":5}]}"#);
    assert_eq!(revision(&from_json(&json, "human").unwrap()), revision(DOC));
    assert!(to_json("ratio: 1/3\n", false, true).unwrap_err().0.contains("rational"));
    assert!(to_json("ratio: 1/3\n", false, false).is_ok());
}

/// A query returns the value with its revision header.
#[test]
fn get_answers_query() {
    let answer = get(DOC, "services[id=api].replicas", "human").unwrap();
    assert!(answer.contains(&format!("@revision {}", revision(DOC).unwrap())));
    assert!(answer.trim_end().ends_with('5'));
    assert!(get("a: [", "a", "human").is_err());
    assert!(revision("@template\na: 1\n").is_err());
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

/// Validation fills defaults and reports issues; a patch can require a schema.
#[test]
fn validate_against_schema() {
    let schema = "@schema demo@1.0.0\n@root Doc\nrecord Doc:\n  name: string\n  port?: int = 80\n";
    let resolved = validate("name: web\n", schema, "human").unwrap();
    assert!(resolved.contains("port: 80"));
    assert!(validate("port: 1\n", schema, "human").is_err());
    let err = patch("name: web\n", "@patch\n- name\n", Some(schema.into())).unwrap_err();
    assert!(err.0.contains("missing required field"));
}

/// A binary frame decodes to the same value and keeps the schema reference.
#[test]
fn binary_round_trip() {
    let src = "@schema demo@1.0.0\na: 1\n";
    for canonical in [false, true] {
        let text = decode(&encode(src, canonical).unwrap(), "human").unwrap();
        assert!(text.starts_with("@schema demo@1.0.0\n"));
        assert_eq!(revision(&text), revision(src));
    }

    assert!(decode(b"nope", "human").is_err());
    let mut trailing = encode(src, false).unwrap();
    trailing.push(0);
    assert!(decode(&trailing, "human").unwrap_err().0.contains("trailing bytes"));
}

/// A document or patch that names another schema is refused.
#[test]
fn schema_reference_must_match() {
    let schema = "@schema demo@1.0.0\n@root Doc\nrecord Doc:\n  name: string\n";
    assert!(validate("@schema demo@1.0.0\nname: web\n", schema, "human").is_ok());
    assert!(validate("@schema billing@2.0.0\nname: web\n", schema, "human").is_err());
    assert!(patch("name: web\n", "@patch billing@2.0.0\n= name: api\n", Some(schema.into())).is_err());
    assert!(patch("name: web\n", "@patch demo@1.0.0\n= name: api\n", Some(schema.into())).is_ok());
}
