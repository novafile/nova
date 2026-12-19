//! `nvf` driven as a process: patching through stdin, in place, and concurrently; redaction of
//! classified values (proposal 0009).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A fresh, empty scratch directory for one test.
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nvf-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A fixed redaction key, so pseudonyms and revision tokens are the same in every run.
const KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

/// `nvf` in `dir`, isolated from the user's catalogs, cache, key and agent detection.
fn command(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nvf"));
    // A clear environment: a coding agent running the tests is not detected.
    c.current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("NOVA_AGENT", "off")
        .env("NOVA_REDACT_KEY", KEY)
        .env("XDG_CACHE_HOME", dir.join(".cache"))
        .env("XDG_CONFIG_HOME", dir.join(".config"))
        .env("LOCALAPPDATA", dir.join(".cache"))
        .env("APPDATA", dir.join(".config"))
        .env_remove("NOVA_CATALOG")
        .env_remove("NOVA_FETCH");
    c
}

/// Runs `nvf` with `args` in `dir`, feeding `stdin`.
fn nvf(dir: &Path, args: &[&str], stdin: &str) -> Output {
    run(command(dir).args(args), stdin)
}

/// Runs `cmd`, feeding `stdin`.
fn run(cmd: &mut Command, stdin: &str) -> Output {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

/// Stdout as text.
fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

#[test]
fn patch_from_stdin_keeps_the_document() {
    let d = scratch("stdin");
    std::fs::write(d.join("add.patch"), "@patch\n+ c: 1\n").unwrap();
    let o = nvf(&d, &["patch", "-", "add.patch"], "a: 1\nb: 5\n");
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stdout(&o), "a: 1\nb: 5\nc: 1\n");

    let o = nvf(&d, &["patch", "-", "add.patch", "-w"], "a: 1\n");
    assert!(!o.status.success(), "{o:?}");
    assert!(!d.join("-").exists());
}

#[test]
fn patch_in_place_keeps_json() {
    let d = scratch("json");
    std::fs::write(d.join("x.json"), "{\"a\": 1}\n").unwrap();
    std::fs::write(d.join("set.patch"), "@patch\na: 1 -> 2\n").unwrap();
    let o = nvf(&d, &["patch", "x.json", "set.patch", "-w"], "");
    assert!(o.status.success(), "{o:?}");
    let json = std::fs::read_to_string(d.join("x.json")).unwrap();
    assert_eq!(json.split_whitespace().collect::<String>(), "{\"a\":2}");
}

#[test]
fn stale_patch_fails_and_leaves_the_file() {
    let d = scratch("stale");
    std::fs::write(d.join("doc.nova"), "a: 1\n").unwrap();
    let rev = stdout(&nvf(&d, &["hash", "doc.nova"], ""));
    std::fs::write(d.join("bump.patch"), format!("@patch {}\n+ b: 2\n", rev.trim())).unwrap();
    assert!(nvf(&d, &["patch", "doc.nova", "bump.patch", "-w"], "").status.success());

    // The document has moved on from the revision the patch was written against.
    let o = nvf(&d, &["patch", "doc.nova", "bump.patch", "-w"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert_eq!(std::fs::read_to_string(d.join("doc.nova")).unwrap(), "a: 1\nb: 2\n");
}

#[test]
fn concurrent_patches_are_not_lost() {
    let d = scratch("parallel");
    std::fs::write(d.join("doc.nova"), "items: []\n").unwrap();
    let children: Vec<_> = (0..8)
        .map(|i| {
            let p = format!("{i}.patch");
            std::fs::write(d.join(&p), format!("@patch\n+ items: {i}\n")).unwrap();
            command(&d).args(["patch", "doc.nova", &p, "-w"]).stderr(Stdio::null()).spawn().unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }

    let o = nvf(&d, &["get", "doc.nova", "items", "--to", "json"], "");
    let mut got: Vec<i32> = serde_json::from_str(&stdout(&o)).unwrap();
    got.sort_unstable();
    assert_eq!(got, (0..8).collect::<Vec<_>>());
}

#[cfg(unix)]
#[test]
fn locking_leaves_no_lock_file() {
    let d = scratch("nolock");
    std::fs::write(d.join("doc.nova"), "a: 1\n").unwrap();
    std::fs::write(d.join("add.patch"), "@patch\n+ b: 2\n").unwrap();
    assert!(nvf(&d, &["patch", "doc.nova", "add.patch", "-w"], "").status.success());
    let mut names: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["add.patch", "doc.nova"]);
}

#[test]
fn fmt_refuses_other_formats() {
    let d = scratch("fmt-yaml");
    // Also valid NOVA text: the extension decides, not the content.
    std::fs::write(d.join("config.yaml"), "a: 1\n").unwrap();
    let o = nvf(&d, &["fmt", "config.yaml", "-w"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("nvf convert config.yaml --to nova -o config.nova"),
        "{o:?}"
    );
    assert_eq!(std::fs::read_to_string(d.join("config.yaml")).unwrap(), "a: 1\n");
}

#[test]
fn patch_prints_in_the_input_format() {
    let d = scratch("patch-format");
    std::fs::write(d.join("x.json"), "{\"a\": 1}\n").unwrap();
    std::fs::write(d.join("x.yaml"), "a: 1\n").unwrap();
    std::fs::write(d.join("x.jsonl"), "{\"a\": 1}\n").unwrap();
    std::fs::write(d.join("set.patch"), "@patch\na: 1 -> 2\n").unwrap();
    std::fs::write(d.join("add.patch"), "@patch\n+ [0].b: 2\n").unwrap();

    let o = nvf(&d, &["patch", "x.json", "set.patch"], "");
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stdout(&o).split_whitespace().collect::<String>(), "{\"a\":2}");

    let o = nvf(&d, &["patch", "x.yaml", "set.patch"], "");
    assert!(o.status.success(), "{o:?}");
    assert_eq!(stdout(&o).trim(), "a: 2");

    // JSON Lines has no writer: printed as NOVA, refused in place.
    let o = nvf(&d, &["patch", "x.jsonl", "add.patch"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(stdout(&o).contains("@compat json"), "{o:?}");
    let o = nvf(&d, &["patch", "x.jsonl", "add.patch", "-w"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
}

#[test]
fn imprecise_json_number_warns_or_fails_with_strict() {
    let d = scratch("pi");
    std::fs::write(d.join("pi.json"), "{\"pi\": 3.1415926535897932384626433832795028841971693993751}\n").unwrap();
    let o = nvf(&d, &["convert", "pi.json", "--to", "nova"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("warning: conversion to NOVA"), "{o:?}");
    assert!(stdout(&o).contains("pi: 3.14159"), "{o:?}");

    let o = nvf(&d, &["convert", "pi.json", "--to", "nova", "--strict"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
}

#[test]
fn record_streams_round_trip() {
    let d = scratch("record-streams");
    std::fs::write(
        d.join("a.jsonl"),
        "{\"id\": 1, \"req\": {\"m\": \"GET\"}}\n{\"id\": 2, \"req\": {\"m\": \"PUT\"}}\n",
    )
    .unwrap();
    let ok = |args: &[&str]| {
        let o = nvf(&d, args, "");
        assert!(o.status.success(), "{args:?}: {o:?}");
        stdout(&o)
    };
    ok(&["convert", "a.jsonl", "--to", "novl", "-o", "a.novl"]);
    assert!(std::fs::read_to_string(d.join("a.novl")).unwrap().contains("@columns {id, req{m}}"));
    ok(&["convert", "a.novl", "--to", "nova", "-o", "a.nova"]);
    ok(&["convert", "a.nova", "--to", "binary-stream", "-o", "a.novb"]);
    ok(&["convert", "a.novb", "--to", "novl", "-o", "b.novl"]);
    assert_eq!(
        std::fs::read_to_string(d.join("a.novl")).unwrap(),
        std::fs::read_to_string(d.join("b.novl")).unwrap()
    );
    assert_eq!(
        ok(&["convert", "b.novl", "--to", "json-compact"]).trim(),
        r#"[{"id":1,"req":{"m":"GET"}},{"id":2,"req":{"m":"PUT"}}]"#
    );

    // A corrupt end marker is a warning, and an error with --strict.
    std::fs::write(d.join("bad.novl"), "@nova 0.2\n{a: 1}\n@end 2\n").unwrap();
    ok(&["convert", "bad.novl", "--to", "json"]);
    assert_eq!(nvf(&d, &["convert", "bad.novl", "--strict", "--to", "json"], "").status.code(), Some(2));
}

#[test]
fn rewrites_never_change_the_format_or_target_stdin() {
    let d = scratch("rewrite");
    let src = "# keep me\nat: @timestamp(\"2024-01-01T00:00:00Z\")\npayload: !failed(\"disk full\")\n";
    std::fs::write(d.join("d.nova"), src).unwrap();

    // Human formatting keeps a variant payload's closing parenthesis.
    let o = nvf(&d, &["fmt", "d.nova"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(stdout(&o).contains("payload: !failed(\"disk full\")\n"), "{}", stdout(&o));

    let o = nvf(&d, &["fmt", "d.nova", "--to", "json", "-w"], "");
    assert!(!o.status.success(), "{o:?}");
    assert_eq!(std::fs::read_to_string(d.join("d.nova")).unwrap(), src);

    for args in [&["fmt", "-", "-w"][..], &["lint", "--fix", "-"][..]] {
        let o = nvf(&d, args, "fooBar: 1\n");
        assert!(!o.status.success(), "{args:?}: {o:?}");
        assert!(!d.join("-").exists(), "{args:?}");
    }

    // --fix still rewrites a real file.
    std::fs::write(d.join("k.nova"), "fooBar: 1\n").unwrap();
    let o = nvf(&d, &["lint", "--fix", "k.nova"], "");
    assert_eq!(std::fs::read_to_string(d.join("k.nova")).unwrap(), "foo_bar: 1\n", "{o:?}");
}

#[test]
fn validate_looks_the_schema_up_in_the_project_catalog() {
    let d = scratch("catalog");
    std::fs::create_dir_all(d.join("schemas")).unwrap();
    std::fs::write(d.join("nova-catalog.nova"), "schemas:\n  - path: schemas/\n").unwrap();
    std::fs::write(d.join("schemas/a.novs"), "@schema acme.test/a@1.2.0\n@root R\nrecord R:\n  n: int\n").unwrap();
    std::fs::write(d.join("ok.nova"), "@schema acme.test/a@1.0.0\nn: 1\n").unwrap();
    std::fs::write(d.join("bad.nova"), "@schema acme.test/a@1.0.0\nn: x\n").unwrap();
    std::fs::write(d.join("other.nova"), "@schema other.test/a@1.0.0\nn: 1\n").unwrap();

    let o = nvf(&d, &["validate", "ok.nova"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(!nvf(&d, &["validate", "bad.nova"], "").status.success());

    // Nothing to find: an error that names the ways out, and no network access.
    let o = nvf(&d, &["validate", "other.nova", "--fetch"], "");
    assert!(!o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("never fetched"), "{o:?}");

    let o = nvf(&d, &["schema", "resolve", "acme.test/a@1.1.0"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(stdout(&o).starts_with("acme.test/a@1.2.0  "), "{}", stdout(&o));
    assert!(stdout(&o).contains("schemas/a.novs") && stdout(&o).contains("sha256:"), "{}", stdout(&o));

    // The meta-schema is built in, also under its old name.
    let o = nvf(&d, &["schema", "resolve", "nova-schema@0.3.2"], "");
    assert!(o.status.success() && stdout(&o).contains("built-in"), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("novafile.dev/meta/schema"), "{o:?}");
}

/// Stderr as text.
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// A schema that imports the standard library and classifies values.
const OPS: &str = "@schema acme.test/ops@1.0.0
@import novafile.dev/std@0.1.0 as std
@root Doc

type Email = std.Email @personal

record Credentials @secret:
  user: string
  password: string

record Service:
  id: string @key
  db_url: std.Uri @secret
  owner?: Email
  pin?: int @secret
  admin?: Credentials
  replicas?: int

record Doc:
  services: list<Service>
";

/// A document with secrets and personal data, against [`OPS`].
const DOC: &str = "@schema acme.test/ops@1.0.0
services:
  - id: api
    db_url: \"postgres://u:pw@db/x\"
    owner: \"ada@example.org\"
    pin: 1234
    admin: {user: root, password: toor}
    replicas: 3
  - id: web
    db_url: \"https://example.org/\"
    owner: \"ada@example.org\"
    replicas: 2
";

/// A scratch directory with a project catalog that finds [`OPS`], and [`DOC`] as `doc.nova`.
fn classified(name: &str) -> PathBuf {
    let d = scratch(name);
    std::fs::create_dir_all(d.join("schemas")).unwrap();
    std::fs::write(d.join("nova-catalog.nova"), "schemas:\n  - path: schemas/\n").unwrap();
    std::fs::write(d.join("schemas/ops.novs"), OPS).unwrap();
    std::fs::write(d.join("doc.nova"), DOC).unwrap();
    d
}

/// Runs `nvf` and returns stdout; fails the test if it fails.
fn ok(d: &Path, args: &[&str]) -> String {
    let o = nvf(d, args, "");
    assert!(o.status.success(), "{args:?}: {o:?}");
    stdout(&o)
}

#[test]
fn get_redacts_secrets_and_pseudonymizes_personal_data() {
    let d = classified("get-redact");
    let out = ok(&d, &["get", "doc.nova", "services"]);
    for secret in ["postgres", "1234", "toor", "root", "ada@example.org"] {
        assert!(!out.contains(secret), "{secret} leaked:\n{out}");
    }

    // The revision would let a reader test guesses of a hidden value: a token replaces it.
    assert!(out.starts_with("@revision k:"), "{out}");
    assert_eq!(out.matches("@redacted(\"p:").count(), 2, "{out}");

    // Raw output: one placeholder per line, equal values with equal pseudonyms.
    let raw = ok(&d, &["get", "doc.nova", "services[*].owner", "-r"]);
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 2, "{raw}");
    assert!(lines[0].starts_with("@redacted(p:") && lines[0] == lines[1], "{raw}");
    assert_eq!(ok(&d, &["get", "doc.nova", "services[0].pin", "-r"]), "@redacted\n");

    let json = ok(&d, &["get", "doc.nova", "services[id=api].admin", "--to", "json-compact"]);
    assert_eq!(json.trim(), r#"{"$redacted":null}"#);

    // Filters that compare a hidden value fail instead of answering.
    let o = nvf(&d, &["get", "doc.nova", "services[?pin<5000].id"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(stderr(&o).contains("filter on classified value"), "{o:?}");
    assert_eq!(ok(&d, &["get", "doc.nova", "services[?replicas>2].id", "-r"]), "api\n");
}

#[test]
fn reveal_shows_what_it_names() {
    let d = classified("reveal");
    let all = ok(&d, &["get", "--reveal", "doc.nova", "services[id=api]"]);
    assert!(
        all.contains("postgres://u:pw@db/x") && all.contains("toor") && !all.contains("@redacted"),
        "{all}"
    );

    let personal = ok(&d, &["get", "doc.nova", "services[id=api]", "--reveal=personal"]);
    assert!(personal.contains("ada@example.org") && !personal.contains("postgres"), "{personal}");
    assert!(personal.contains("db_url: @redacted"), "{personal}");

    let one = ok(&d, &["get", "doc.nova", "services", "--reveal=services[id=api].db_url"]);
    assert!(one.contains("postgres://u:pw@db/x"), "{one}");
    assert!(!one.contains("https://example.org/") && !one.contains("ada@example.org"), "{one}");

    let resolved = ok(&d, &["validate", "doc.nova", "--resolve"]);
    assert!(resolved.contains("db_url: @redacted") && !resolved.contains("toor"), "{resolved}");
    assert!(ok(&d, &["validate", "doc.nova", "--resolve", "--reveal"]).contains("toor"));
}

#[test]
fn convert_redacts_and_refuses_binary_placeholders() {
    let d = classified("convert");
    let json = ok(&d, &["convert", "doc.nova", "--to", "json-compact"]);
    assert!(json.contains(r#""db_url":{"$redacted":null}"#) && !json.contains("toor"), "{json}");

    let o = nvf(&d, &["convert", "doc.nova", "--to", "json", "--strict"], "");
    assert_eq!(o.status.code(), Some(2), "redaction is a lossy conversion: {o:?}");

    for to in ["binary", "cbor", "binary-stream", "yaml", "toml"] {
        let o = nvf(&d, &["convert", "doc.nova", "--to", to], "");
        assert_eq!(o.status.code(), Some(2), "{to}: {o:?}");
        assert!(stderr(&o).contains("use --reveal or a text format"), "{to}: {o:?}");
    }

    let o = nvf(&d, &["convert", "doc.nova", "--to", "cbor", "--reveal"], "");
    assert!(o.status.success(), "{o:?}");
}

#[test]
fn patch_accepts_the_token_from_get() {
    let d = classified("token");
    let out = ok(&d, &["--agent", "on", "get", "doc.nova", "services[id=api].replicas"]);
    let token = out.lines().next().and_then(|l| l.strip_prefix("@revision ")).unwrap();
    assert!(token.starts_with("k:"), "{out}");
    // The token stands for the stored document, not for the view.
    assert_eq!(
        ok(&d, &["--agent", "on", "get", "doc.nova", "services"]).lines().next(),
        Some(out.lines().next().unwrap())
    );

    std::fs::write(
        d.join("p.patch"),
        format!("@patch {token}\n@scope services[id=api]\nreplicas: 3 -> 4\n= db_url: \"postgres://new\"\n"),
    )
    .unwrap();
    ok(&d, &["patch", "doc.nova", "p.patch", "-w"]);
    let doc = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(doc.contains("replicas: 4") && doc.contains("postgres://new"), "{doc}");

    // The document has moved on, so the same token is stale.
    let o = nvf(&d, &["patch", "doc.nova", "p.patch", "-w"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(stderr(&o).contains("conflict") && !stderr(&o).contains("sha256:"), "{o:?}");

    // A placeholder from a redacted view cannot be written back.
    std::fs::write(d.join("back.patch"), "@patch\n= services[id=api].db_url: @redacted\n").unwrap();
    assert_eq!(nvf(&d, &["patch", "doc.nova", "back.patch"], "").status.code(), Some(2));
}

#[test]
fn diff_reports_changed_classified_values_without_them() {
    let d = classified("diff");
    std::fs::write(
        d.join("new.nova"),
        DOC.replace("postgres://u:pw@db/x", "postgres://u:pw2@db/x")
            .replace("replicas: 3", "replicas: 4"),
    )
    .unwrap();
    let out = ok(&d, &["diff", "doc.nova", "new.nova"]);
    assert!(out.contains("= services[id=api].db_url: @redacted\n"), "{out}");
    assert!(out.contains("services[id=api].replicas: 3 -> 4\n"), "{out}");
    assert!(!out.contains("postgres"), "{out}");

    assert!(ok(&d, &["--agent", "on", "diff", "doc.nova", "new.nova"]).contains("@base k:"));
    assert!(ok(&d, &["diff", "--reveal", "doc.nova", "new.nova"]).contains("pw2"));
}

#[test]
fn unresolvable_schema_is_refused_in_agent_mode() {
    let d = classified("lost");
    std::fs::write(d.join("lost.nova"), DOC.replace("acme.test/ops", "acme.test/missing")).unwrap();
    for args in [
        &["--agent", "on", "get", "lost.nova", "services"][..],
        &["--agent", "on", "get", "lost.nova", "services", "--reveal=personal"],
        &["--agent", "on", "convert", "lost.nova", "--to", "json"],
        &["--agent", "on", "diff", "lost.nova", "doc.nova"],
        &["--agent", "on", "hash", "lost.nova"],
    ] {
        let o = nvf(&d, args, "");
        assert_eq!(o.status.code(), Some(2), "{args:?}: {o:?}");
        assert!(stdout(&o).is_empty() && stderr(&o).contains("--no-schema"), "{args:?}: {o:?}");
    }

    let o = nvf(&d, &["--agent", "on", "get", "lost.nova", "services[0].id", "-r", "--no-schema"], "");
    assert!(o.status.success() && stderr(&o).contains("without classification"), "{o:?}");
    assert_eq!(stdout(&o), "api\n");

    // Outside agent mode, a person gets the values and a warning.
    let o = nvf(&d, &["get", "lost.nova", "services[0].db_url", "-r"], "");
    assert!(o.status.success() && stderr(&o).contains("cannot find the schema"), "{o:?}");
    assert!(stdout(&o).contains("postgres"), "{o:?}");
    assert_eq!(ok(&d, &["get", "lost.nova", "services[0].id", "-r", "--reveal"]), "api\n");

    // A document that is invalid against its schema cannot be classified either.
    std::fs::write(d.join("bad.nova"), "@schema acme.test/ops@1.0.0\nservices: [{id: x, db_url: 3, pin: 1234}]\n").unwrap();
    let o = nvf(&d, &["--agent", "on", "get", "bad.nova", "services"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(stdout(&o).is_empty() && stderr(&o).contains("cannot be classified"), "{o:?}");

    // Without @schema nothing is classified, and nothing changes.
    std::fs::write(d.join("plain.nova"), "password: hunter2\n").unwrap();
    assert_eq!(ok(&d, &["get", "plain.nova", "password", "-r"]), "hunter2\n");
}

#[test]
fn schema_files_import_std_and_catalog_schemas() {
    let d = classified("import");
    let doc = DOC.lines().skip(1).collect::<Vec<_>>().join("\n");
    std::fs::write(d.join("bare.nova"), doc).unwrap();
    let o = nvf(&d, &["validate", "bare.nova", "--schema", "schemas/ops.novs"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(ok(&d, &["schema", "fmt", "schemas/ops.novs"]).contains("@import novafile.dev/std@0.1.0"));
    std::fs::write(d.join("bad.nova"), "services: [{id: x, db_url: \"not a uri\"}]\n").unwrap();
    assert!(!nvf(&d, &["validate", "bad.nova", "--schema", "schemas/ops.novs"], "").status.success());

    // Imports of other schemas resolve through the catalogs.
    std::fs::write(d.join("schemas/base.novs"), "@schema acme.test/base@1.0.0\ntype Name = string @len(1..8)\n").unwrap();
    std::fs::write(
        d.join("app.novs"),
        "@schema acme.test/app@1.0.0\n@import acme.test/base@1.0.0 as base\n@root R\nrecord R:\n  name: base.Name\n",
    )
    .unwrap();
    std::fs::write(d.join("app.nova"), "name: short\n").unwrap();
    std::fs::write(d.join("long.nova"), "name: much-too-long\n").unwrap();
    assert!(nvf(&d, &["validate", "app.nova", "--schema", "app.novs"], "").status.success());
    assert!(!nvf(&d, &["validate", "long.nova", "--schema", "app.novs"], "").status.success());
}

#[test]
fn key_file_is_made_once_and_private() {
    let d = classified("keyfile");
    let get = || run(command(&d).env_remove("NOVA_REDACT_KEY").args(["get", "doc.nova", "services[0].owner"]), "");
    let first = stdout(&get());
    let path = d.join(".cache/nova/redact.key");
    assert!(path.is_file(), "{first}");
    assert_eq!(std::fs::read_to_string(&path).unwrap().len(), 64);
    assert_eq!(stdout(&get()), first, "the key is reused");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn lint_errors_fail_the_run() {
    let d = scratch("lint-error");
    std::fs::write(
        d.join("s.novs"),
        "@schema acme.test/l@1.0.0\n@root R\nrecord R:\n  token: string @secret = \"x\"\n",
    )
    .unwrap();
    let o = nvf(&d, &["lint", "s.novs", "--format", "json"], "");
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(stdout(&o).contains(r#""level":"error""#), "{o:?}");
}

#[test]
fn conflicts_do_not_show_classified_values() {
    let d = classified("conflict");
    for (name, body) in [
        ("leaf", "services[id=api].db_url: \"guess\" -> \"y\"\n"),
        ("test", "? services[id=api].db_url: \"guess\"\n"),
        ("container", "services[id=api]: {id: api} -> {id: api}\n"),
    ] {
        std::fs::write(d.join("c.patch"), format!("@patch\n{body}")).unwrap();
        let o = nvf(&d, &["patch", "doc.nova", "c.patch"], "");
        assert_eq!(o.status.code(), Some(2), "{name}: {o:?}");
        let err = stderr(&o);
        assert!(err.contains("did not match") && !err.contains("postgres"), "{name}: {err}");
    }

    // Conflicts on unclassified values still show both sides.
    std::fs::write(d.join("c.patch"), "@patch\nservices[id=api].replicas: 9 -> 4\n").unwrap();
    assert!(stderr(&nvf(&d, &["patch", "doc.nova", "c.patch"], "")).contains("found 3"));
}

#[test]
fn render_redacts_imported_classified_values() {
    let d = classified("render");
    std::fs::write(
        d.join("t.nova"),
        "@template\n@import \"doc.nova\" as d\nurl: $d.services[0].db_url\nn: $d.services[0].replicas\n",
    )
    .unwrap();
    let out = ok(&d, &["render", "t.nova"]);
    assert!(out.contains("url: @redacted") && !out.contains("postgres"), "{out}");
    assert!(ok(&d, &["render", "--reveal", "t.nova"]).contains("postgres"));
    let o = nvf(&d, &["render", "t.nova", "--to", "yaml"], "");
    assert!(!o.status.success() && !stdout(&o).contains("postgres"), "{o:?}");

    // A file is a deployment artefact: it gets the values in clear.
    ok(&d, &["render", "t.nova", "-o", "out.nova"]);
    assert!(std::fs::read_to_string(d.join("out.nova")).unwrap().contains("postgres"));
}

#[test]
fn reordered_sets_hide_the_right_element_everywhere() {
    let d = scratch("set-order");
    std::fs::create_dir_all(d.join("schemas")).unwrap();
    std::fs::write(d.join("nova-catalog.nova"), "schemas:\n  - path: schemas/\n").unwrap();
    std::fs::write(
        d.join("schemas/s.novs"),
        "@schema acme.test/s@1.0.0\n@root R\nrecord E:\n  name: string\n  pin?: string @secret\nrecord R:\n  items: set<E>\n  n: int = 1\n",
    )
    .unwrap();
    // Out of canonical order: the element with the secret comes first.
    let doc = "@schema acme.test/s@1.0.0\nitems:\n  - {name: z, pin: \"9876\"}\n  - {name: a}\n";
    std::fs::write(d.join("doc.nova"), doc).unwrap();
    let out = ok(&d, &["get", "doc.nova", "items"]);
    assert!(!out.contains("9876") && out.contains("z,@redacted"), "{out}");
    // The view keeps the stored form: no default `n` appears.
    assert!(!ok(&d, &["get", "doc.nova", "."]).contains("n: 1"));

    std::fs::write(d.join("c.patch"), "@patch\n? items[0].pin: \"0000\"\n").unwrap();
    let err = stderr(&nvf(&d, &["patch", "doc.nova", "c.patch"], ""));
    assert!(err.contains("did not match") && !err.contains("9876"), "{err}");

    std::fs::write(d.join("new.nova"), doc.replace("9876", "1111")).unwrap();
    let diff = ok(&d, &["diff", "doc.nova", "new.nova"]);
    assert!(!diff.contains("9876") && !diff.contains("1111"), "{diff}");
}

#[test]
fn validate_and_patch_output_hide_classified_values() {
    let d = classified("echo");
    std::fs::write(d.join("bad.nova"), DOC.replace("replicas: 3", "replicas: lots")).unwrap();
    let err = stderr(&nvf(&d, &["validate", "bad.nova"], ""));
    assert!(err.contains("replicas") && !err.contains("postgres"), "{err}");

    std::fs::write(d.join("p.patch"), "@patch\nservices[id=api].replicas: 3 -> 4\n").unwrap();
    let out = ok(&d, &["patch", "doc.nova", "p.patch"]);
    assert!(out.contains("replicas: 4") && !out.contains("postgres"), "{out}");
}

#[test]
fn hash_stats_and_fmt_do_not_show_classified_values() {
    let d = classified("other-sinks");
    let hash = ok(&d, &["hash", "doc.nova"]);
    assert!(hash.starts_with("k:"), "{hash}");
    assert!(ok(&d, &["hash", "--reveal", "doc.nova"]).starts_with("sha256:"));

    let json = ok(&d, &["fmt", "doc.nova", "--to", "json"]);
    assert!(json.contains("$redacted") && !json.contains("postgres"), "{json}");
    assert!(ok(&d, &["fmt", "doc.nova", "--to", "json", "--reveal"]).contains("postgres"));

    let plain = ok(&d, &["stats", "--reveal", "doc.nova"]);
    assert_ne!(ok(&d, &["stats", "doc.nova"]), plain, "sizes are those of the redacted view");
}

#[test]
fn the_key_file_is_made_once_and_hash_needs_a_key() {
    let d = classified("key-file");
    let keyless = || {
        let mut c = command(&d);
        c.env_remove("NOVA_REDACT_KEY");
        c
    };
    let hash = || run(keyless().args(["hash", "doc.nova"]), "");
    let (a, b) = (hash(), hash());
    assert!(a.status.success() && stdout(&a).starts_with("k:"), "{a:?}");
    assert_eq!(stdout(&a), stdout(&b), "the key file keeps the token stable");

    let key = d.join(".cache/nova/redact.key");
    let dir = key.parent().unwrap();
    assert_eq!(std::fs::read_to_string(&key).unwrap().len(), 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(names.iter().all(|n| !n.to_string_lossy().ends_with(".tmp")), "{names:?}");

    // A broken key file: no stable token, so hash fails instead of printing a random one.
    std::fs::write(&key, "").unwrap();
    let o = hash();
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(stderr(&o).contains("NOVA_REDACT_KEY") && stderr(&o).contains("delete the file"), "{o:?}");
    assert!(stdout(&run(keyless().args(["hash", "--reveal", "doc.nova"]), "")).starts_with("sha256:"));
}

/// `fmt -w` takes the same lock as `patch -w`, so it never writes back a stale copy.
#[cfg(unix)]
#[test]
fn fmt_in_place_waits_for_the_lock() {
    let d = scratch("fmt-lock");
    std::fs::write(d.join("doc.nova"), "a:   1\n").unwrap();
    let held = std::fs::File::open(d.join("doc.nova")).unwrap();
    held.lock().unwrap();
    let mut fmt = command(&d).args(["fmt", "doc.nova", "-w"]).stderr(Stdio::null()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(fmt.try_wait().unwrap().is_none(), "fmt -w wrote while another process held the lock");

    drop(held);
    assert!(fmt.wait().unwrap().success());
    assert_eq!(std::fs::read_to_string(d.join("doc.nova")).unwrap(), "a: 1\n");
}

/// `fmt -w` refuses schemas, whose writer would drop their comments.
#[test]
fn fmt_refuses_to_rewrite_schemas() {
    let d = scratch("fmt-novs");
    let src = "# SPDX-License-Identifier: MIT\n@schema acme.dev/a@1.0.0\n@root A\n\nrecord A:\n  a: int\n";
    std::fs::write(d.join("a.novs"), src).unwrap();
    let o = nvf(&d, &["fmt", "a.novs", "-w"], "");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert_eq!(std::fs::read_to_string(d.join("a.novs")).unwrap(), src);
    assert!(nvf(&d, &["fmt", "a.novs"], "").status.success());
}

/// `patch -w` on YAML says that comments are not kept.
#[test]
fn patch_in_place_notes_lost_comments() {
    let d = scratch("yaml-comments");
    std::fs::write(d.join("x.yaml"), "# keep\na: 1\n").unwrap();
    std::fs::write(d.join("set.patch"), "@patch\na: 1 -> 2\n").unwrap();
    let o = nvf(&d, &["patch", "x.yaml", "set.patch", "-w"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("comments are not kept"), "{o:?}");
}

/// A patch and its document cannot both be read from stdin.
#[test]
fn patch_rejects_two_stdins() {
    let d = scratch("two-stdins");
    let o = nvf(&d, &["patch", "-", "-"], "@patch\n+ a: 1\n");
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("both come from stdin"), "{o:?}");
}

/// Output goes through a symlink to its target, also when the target does not exist yet.
#[cfg(unix)]
#[test]
fn output_writes_through_a_dangling_symlink() {
    let d = scratch("dangling");
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("a.nova"), "a: 1\n").unwrap();
    std::os::unix::fs::symlink("sub/target.json", d.join("link.json")).unwrap();
    let o = nvf(&d, &["convert", "a.nova", "--to", "json", "-o", "link.json"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(std::fs::symlink_metadata(d.join("link.json")).unwrap().file_type().is_symlink());
    assert!(std::fs::read_to_string(d.join("sub/target.json")).unwrap().contains("\"a\""));
}

/// `validate --partial` accepts one layer of a layered configuration, which full
/// validation rejects (proposal 0010).
#[test]
fn validate_partial_accepts_a_layer() {
    let d = scratch("partial");
    std::fs::write(
        d.join("s.novs"),
        "@root Db\n\nrecord Db @one_of(url, url_file):\n  host: string\n  port: u16 = 5432\n  url?: string\n  url_file?: string\n",
    )
    .unwrap();
    std::fs::write(d.join("layer.nova"), "port: 6543\n").unwrap();
    std::fs::write(d.join("bad.nova"), "port: x\n").unwrap();

    assert!(!nvf(&d, &["validate", "layer.nova", "--schema", "s.novs"], "").status.success());
    let o = nvf(&d, &["validate", "layer.nova", "--schema", "s.novs", "--partial"], "");
    assert!(o.status.success(), "{o:?}");
    // No defaults are filled in for a layer.
    let layer = ok(&d, &["validate", "layer.nova", "--schema", "s.novs", "--partial", "--resolve"]);
    assert!(layer.contains("port: 6543") && !layer.contains("host"), "{layer}");
    assert!(!nvf(&d, &["validate", "bad.nova", "--schema", "s.novs", "--partial"], "").status.success());
}

/// A throwaway age identity for the sealing tests (proposal 0012), made for this run.
fn test_identity() -> &'static str {
    use age::secrecy::ExposeSecret as _;
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| x25519_identity().to_string().expose_secret().to_owned())
}

/// `nvf` in `dir` with [`test_identity`] as `NOVA_IDENTITY`.
fn nvf_with_key(dir: &Path, args: &[&str], stdin: &str) -> Output {
    run(command(dir).env("NOVA_IDENTITY", test_identity()).args(args), stdin)
}

/// Runs that pin data keys at the same time keep every pin: the pins file is locked
/// for its read-modify-write.
#[test]
fn concurrent_pins_are_kept() {
    let d = classified("pins");
    std::fs::write(d.join("doc.nova"), DOC).unwrap();
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let names: Vec<String> = (0..12).map(|n| format!("doc{n}.nova")).collect();
    for n in &names {
        std::fs::copy(d.join("doc.nova"), d.join(n)).unwrap();
    }

    let runs: Vec<std::process::Child> = names
        .iter()
        .map(|n| {
            command(&d)
                .env("NOVA_IDENTITY", test_identity())
                .args(["unseal", n])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut r in runs {
        assert!(r.wait().unwrap().success());
    }

    let pins = std::fs::read_to_string(d.join(".config/nova/known-keys")).unwrap();
    for n in &names {
        assert!(pins.lines().any(|l| l.ends_with(&format!("/{n}"))), "{n} not pinned:\n{pins}");
    }
}

/// Sealing leaves no secret in the file, keeps comments and clear values, and the
/// key's holder gets the typed values back; without the key they stay hidden.
#[test]
fn sealed_documents_hide_secrets_from_grep() {
    let d = classified("seal");
    let doc = d.join("doc.nova");
    std::fs::write(&doc, format!("# deployment\n{DOC}")).unwrap();
    let o = nvf_with_key(&d, &["seal", "doc.nova"], "");
    assert!(o.status.success(), "{o:?}");
    assert!(stderr(&o).contains("remain in version control history"), "{o:?}");

    let text = std::fs::read_to_string(&doc).unwrap();
    for secret in ["postgres://u:pw@db/x", "1234", "toor", "https://example.org/"] {
        assert!(!text.contains(secret), "{secret} leaked:\n{text}");
    }

    assert!(text.starts_with("# deployment\n@schema acme.test/ops@1.0.0\n@seal age "), "{text}");
    assert!(text.contains("ada@example.org") && text.contains("replicas: 3"), "{text}");
    assert!(nvf(&d, &["validate", "doc.nova"], "").status.success());

    // With the key: typed clear values. Without it: redacted, and --reveal keeps them sealed.
    let o = nvf_with_key(&d, &["get", "doc.nova", "services[id=api].pin", "--reveal", "--bare"], "");
    assert_eq!(stdout(&o).trim(), "1234", "{o:?}");
    assert_eq!(ok(&d, &["get", "doc.nova", "services[id=api].db_url", "--bare"]).trim(), "@redacted");
    // --reveal without a key fails instead of handing on ciphertext as the secret.
    let o = nvf(&d, &["get", "doc.nova", "services[id=api].db_url", "--reveal", "--bare"], "");
    assert!(!o.status.success() && !stdout(&o).contains("@sealed("), "{o:?}");

    // Unsealing prints, and refuses to overwrite the sealed file.
    let o = nvf_with_key(&d, &["unseal", "doc.nova"], "");
    assert!(stdout(&o).contains("postgres://u:pw@db/x") && !stdout(&o).contains("@seal"), "{o:?}");
    assert!(!nvf_with_key(&d, &["unseal", "doc.nova", "-o", "doc.nova"], "").status.success());
}

/// `nvf secret set` takes the value from stdin and stores it sealed; only that line changes.
#[test]
fn secret_set_never_writes_clear_values() {
    let d = classified("secret-set");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let before = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    let o = nvf_with_key(&d, &["secret", "set", "doc.nova", "services[id=web].db_url"], "https://rotated.example/\n");
    assert!(o.status.success(), "{o:?}");
    let after = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(!after.contains("rotated"), "{after}");
    let changed: Vec<_> = before.lines().zip(after.lines()).filter(|(a, b)| a != b).collect();
    assert_eq!(changed.len(), 1, "{before}\n---\n{after}");

    let o = nvf_with_key(&d, &["get", "doc.nova", "services[id=web].db_url", "--reveal", "--bare", "-r"], "");
    assert_eq!(stdout(&o).trim(), "https://rotated.example/", "{o:?}");
    let o = nvf_with_key(&d, &["secret", "set", "doc.nova", "services[id=web].pin", "--typed"], "99");
    assert!(o.status.success(), "{o:?}");
    assert!(
        !nvf_with_key(&d, &["secret", "set", "doc.nova", "services[id=web].replicas", "--typed"], "5")
            .status
            .success()
    );
}

/// Without the key, `nvf secret set` writes a write-only value for the recipients it is
/// given; the key holder reads it, and the next keyed write replaces it.
#[test]
fn write_only_secrets_need_no_key() {
    let d = classified("secret-write-only");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let me = test_identity().parse::<age::x25519::Identity>().unwrap().to_public().to_string();
    let o = nvf(
        &d,
        &["secret", "set", "doc.nova", "services[id=web].db_url", "--recipient", &me],
        "https://write-only.example/\n",
    );
    assert!(o.status.success(), "{o:?}");
    assert!(
        stderr(&o).contains("write-only value instead") && stderr(&o).contains("sealed write-only for"),
        "{o:?}"
    );
    let text = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(!text.contains("write-only.example"), "{text}");

    let o = nvf_with_key(&d, &["get", "doc.nova", "services[id=web].db_url", "--reveal", "--bare", "-r"], "");
    assert_eq!(stdout(&o).trim(), "https://write-only.example/", "{o:?}");

    // Without any recipient it refuses, as there is no terminal to confirm the header's.
    let o = nvf(&d, &["secret", "set", "doc.nova", "services[id=web].db_url", "--write-only"], "x\n");
    assert!(!o.status.success() && stderr(&o).contains("no recipient for a write-only value"), "{o:?}");

    let before = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let after = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(after.len() < before.len(), "the write-only value is replaced by a keyed one");
    let o = nvf_with_key(&d, &["get", "doc.nova", "services[id=web].db_url", "--reveal", "--bare", "-r"], "");
    assert_eq!(stdout(&o).trim(), "https://write-only.example/", "{o:?}");
}

/// A sealed document converted to JSON or a binary frame and back still unseals: both
/// carry the `@seal` lines (proposal 0012.4.5).
#[test]
fn sealed_documents_survive_conversion() {
    let d = classified("seal-convert");
    assert!(nvf_with_key(&d, &["seal", "doc.nova", "--personal"], "").status.success());
    for (to, ext) in [("json", "json"), ("binary", "novb")] {
        let out = format!("doc.{ext}");
        let o = nvf(&d, &["convert", "doc.nova", "--to", to, "-o", &out, "--strict"], "");
        assert!(o.status.success(), "{to}: {o:?}");
        let o = nvf(&d, &["convert", &out, "--to", "nova", "-o", "back.nova"], "");
        assert!(o.status.success(), "{to}: {o:?}");
        let back = std::fs::read_to_string(d.join("back.nova")).unwrap();
        assert!(back.contains("@seal age "), "{to}: {back}");
        // The schema line is NOVA text's; add it back to unseal.
        std::fs::write(d.join("back.nova"), format!("@schema acme.test/ops@1.0.0\n{back}")).unwrap();
        let o = nvf_with_key(&d, &["get", "back.nova", "services[id=api].pin", "--reveal", "--bare"], "");
        assert_eq!(stdout(&o).trim(), "1234", "{to}: {o:?}");
    }
}

/// A patch that writes a classified value into a sealed document stores it sealed.
#[test]
fn patches_to_sealed_documents_seal_new_values() {
    let d = classified("seal-patch");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    std::fs::write(
        d.join("p.nova"),
        "@patch\n= services[id=api].db_url: \"postgres://new\"\n= services[id=api].replicas: 4\n",
    )
    .unwrap();
    let o = nvf_with_key(&d, &["patch", "doc.nova", "p.nova", "-w"], "");
    assert!(o.status.success(), "{o:?}");
    let text = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(!text.contains("postgres://new") && text.contains("replicas: 4"), "{text}");

    // Without the key, the patch is refused rather than storing the value in clear.
    std::fs::write(d.join("p.nova"), "@patch\n= services[id=web].db_url: \"https://leak/\"\n").unwrap();
    assert!(!nvf(&d, &["patch", "doc.nova", "p.nova", "-w"], "").status.success());
    assert!(!std::fs::read_to_string(d.join("doc.nova")).unwrap().contains("leak"));
}

/// Agents get no key from the user's identity file, only from the host's `NOVA_IDENTITY`.
#[test]
fn agents_unseal_only_with_a_host_identity() {
    let d = classified("seal-agent");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    std::fs::create_dir_all(d.join(".config/nova")).unwrap();
    std::fs::write(d.join(".config/nova/identities"), test_identity()).unwrap();
    let human = nvf(&d, &["unseal", "doc.nova"], "");
    assert!(human.status.success(), "{human:?}");
    for args in [&["unseal", "doc.nova"][..], &["get", "doc.nova", "services", "--reveal"]] {
        let agent = run(command(&d).env("NOVA_AGENT", "on").args(args), "");
        let err = stderr(&agent);
        // Refused, and without directions to a key.
        assert!(!agent.status.success() && err.contains("agents do not unseal"), "{args:?}: {agent:?}");
        assert!(!err.contains("NOVA_IDENTITY") && !err.contains("identities"), "{err}");
    }
}

/// A rotation that would drop a `@seal` line nvf cannot wrap again is refused.
#[test]
fn rotation_keeps_foreign_stanzas() {
    let d = classified("seal-rotate");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let doc = d.join("doc.nova");
    let text = std::fs::read_to_string(&doc).unwrap();
    let at = text.find("@seal ").unwrap();
    std::fs::write(&doc, format!("{}@seal test-kms AAAA arn:test\n{}", &text[..at], &text[at..])).unwrap();
    let o = nvf_with_key(&d, &["seal", "doc.nova", "--rotate"], "");
    assert!(!o.status.success() && stderr(&o).contains("--recipient"), "{o:?}");
    assert!(std::fs::read_to_string(&doc).unwrap().contains("test-kms"));
}

/// `nvf lint` flags secrets stored in clear, and stops once they are sealed.
#[test]
fn lint_flags_secrets_in_clear() {
    let d = classified("lint-clear");
    let o = nvf(&d, &["lint", "doc.nova"], "");
    assert!(
        stdout(&o).contains("classified-in-clear") || stderr(&o).contains("classified-in-clear"),
        "{o:?}"
    );
    for secret in ["toor", "1234", "postgres://u:pw"] {
        assert!(!format!("{o:?}").contains(secret), "{o:?}");
    }
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let o = nvf(&d, &["lint", "doc.nova"], "");
    assert!(!format!("{o:?}").contains("classified-in-clear"), "{o:?}");
}

/// `nvf edit` refuses a temporary directory inside the project, where the clear copy
/// could be read or committed, and otherwise reseals what the editor saved.
#[test]
fn edit_keeps_clear_copies_out_of_the_project() {
    let d = classified("seal-edit");
    // Its own project root, so the system temporary directory is outside it even when
    // that lies in another repository (the Taskfile points TMPDIR into target/).
    std::fs::create_dir_all(d.join(".git")).unwrap();
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let before = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    let inside = d.join("tmp");
    std::fs::create_dir_all(&inside).unwrap();
    let edit = |tmp: &Path| {
        let mut c = command(&d);
        c.env("NOVA_IDENTITY", test_identity())
            .env_remove("XDG_RUNTIME_DIR")
            .env("TMPDIR", tmp)
            .env("VISUAL", "true")
            .args(["edit", "doc.nova"]);
        run(&mut c, "")
    };

    let o = edit(&inside);
    assert!(!o.status.success() && stderr(&o).contains("directory is inside"), "{o:?}");
    assert_eq!(std::fs::read_dir(&inside).unwrap().count(), 0);

    let outside = std::env::temp_dir();
    let o = edit(&outside);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(std::fs::read_to_string(d.join("doc.nova")).unwrap(), before, "nothing edited, nothing resealed");
}

/// `nvf keygen` writes a private identity that seals and unseals, never overwrites
/// one, and makes none for agents.
#[test]
fn keygen_makes_a_private_identity() {
    let d = classified("keygen");
    let o = nvf(&d, &["keygen", "-o", "id.txt"], "");
    assert!(o.status.success(), "{o:?}");
    let recipient = stdout(&o).trim().to_owned();
    assert!(recipient.starts_with("age1"), "{recipient}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(d.join("id.txt")).unwrap().permissions().mode() & 0o777, 0o600);
    }

    assert!(!nvf(&d, &["keygen", "-o", "id.txt"], "").status.success(), "overwrote the identity");
    let id = d.join("id.txt");
    let seal = run(command(&d).env("NOVA_IDENTITY", &id).args(["seal", "doc.nova"]), "");
    assert!(seal.status.success(), "{seal:?}");
    assert!(std::fs::read_to_string(d.join("doc.nova")).unwrap().contains(&recipient));
    assert!(run(command(&d).env("NOVA_IDENTITY", &id).args(["unseal", "doc.nova"]), "").status.success());

    let agent = run(command(&d).env("NOVA_AGENT", "on").args(["keygen", "-o", "agent.txt"]), "");
    assert!(!agent.status.success() && !d.join("agent.txt").exists(), "{agent:?}");
}

/// `--passphrase` wraps the data key under `NOVA_PASSPHRASE` with Argon2id: no age
/// identity needed, another passphrase does not unseal, and a rotation keeps it.
#[test]
fn passphrase_seals_without_an_identity() {
    let d = classified("passphrase");
    let with = |pass: &str, args: &[&str]| run(command(&d).env("NOVA_PASSPHRASE", pass).args(args), "");
    assert!(
        !nvf(&d, &["seal", "--passphrase", "doc.nova"], "").status.success(),
        "sealed without a passphrase"
    );
    let seal = with("pw", &["seal", "--passphrase", "doc.nova"]);
    assert!(seal.status.success(), "{seal:?}");
    let sealed = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(sealed.contains("@seal argon2id(m=65536,t=3,p=4,salt="), "{sealed}");

    assert!(with("pw", &["unseal", "doc.nova"]).status.success());
    assert!(!with("other", &["unseal", "doc.nova"]).status.success());
    assert!(
        !with("pw", &["seal", "--rotate", "doc.nova"]).status.success(),
        "rotated without naming recipients"
    );
    assert!(with("pw", &["seal", "--rotate", "--keep-recipients", "doc.nova"]).status.success());
    let rotated = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    assert!(rotated.contains("@seal argon2id(") && rotated != sealed);
    assert!(with("pw", &["unseal", "doc.nova"]).status.success());
}

/// `NOVA_IDENTITY` may hold an identity file's text; a value that is no key and no
/// file is never repeated, and a public key is named as the mistake it is.
#[test]
fn identity_values_never_show_in_errors() {
    let d = classified("identity-env");
    let text = format!("# public key: age1example\n{}\n", test_identity());
    assert!(run(command(&d).env("NOVA_IDENTITY", &text).args(["seal", "doc.nova"]), "").status.success());
    let o = run(command(&d).env("NOVA_IDENTITY", &text).args(["unseal", "doc.nova"]), "");
    assert!(o.status.success(), "{o:?}");

    let o = run(command(&d).env("NOVA_IDENTITY", "s3cr3t-not-a-path").args(["unseal", "doc.nova"]), "");
    assert!(!o.status.success() && !stderr(&o).contains("s3cr3t"), "{o:?}");
    let o = run(command(&d).env("NOVA_IDENTITY", "age1qqqq").args(["unseal", "doc.nova"]), "");
    assert!(stderr(&o).contains("public key"), "{o:?}");
}

/// Someone who can write the file replaces its data key with one they hold, or edits
/// the label of your `@seal` line: your next write is refused, until you trust the key.
#[test]
fn replaced_keys_are_not_written_under() {
    let d = classified("key-swap");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    assert!(nvf_with_key(&d, &["unseal", "doc.nova"], "").status.success());
    let mine = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    let label = mine
        .lines()
        .find(|l| l.starts_with("@seal age "))
        .unwrap()
        .rsplit(' ')
        .next()
        .unwrap()
        .to_owned();

    // The forger seals a copy for you and for themselves, under a key they hold.
    let forged = d.join("forged");
    std::fs::create_dir_all(&forged).unwrap();
    std::fs::write(forged.join("doc.nova"), DOC).unwrap();
    std::fs::copy(d.join("nova-catalog.nova"), forged.join("nova-catalog.nova")).unwrap();
    std::fs::create_dir_all(forged.join("schemas")).unwrap();
    std::fs::copy(d.join("schemas/ops.novs"), forged.join("schemas/ops.novs")).unwrap();
    let o = nvf(
        &forged,
        &[
            "seal",
            "doc.nova",
            "--recipient",
            &label,
            "--recipient",
            "age1lggyhqrw2nlhcxprm67z43rta597azn8gknawjehu9d9dl0jq3yqqvfafg",
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}");
    std::fs::copy(forged.join("doc.nova"), d.join("doc.nova")).unwrap();

    let set = nvf_with_key(&d, &["secret", "set", "doc.nova", "services[id=api].db_url"], "postgres://new/x");
    assert!(!set.status.success() && stderr(&set).contains("secret trust"), "{set:?}");
    assert!(nvf_with_key(&d, &["unseal", "doc.nova"], "").status.success(), "reads only warn");
    assert!(nvf_with_key(&d, &["secret", "trust", "doc.nova"], "").status.success());
    let set = nvf_with_key(&d, &["secret", "set", "doc.nova", "services[id=api].db_url"], "postgres://new/x");
    assert!(set.status.success(), "{set:?}");

    // A label of your own line, edited to another key: writes and rotations refuse.
    std::fs::write(d.join("doc.nova"), &mine).unwrap();
    assert!(nvf_with_key(&d, &["secret", "trust", "doc.nova"], "").status.success());
    let edited = mine.replace(&label, "age1lggyhqrw2nlhcxprm67z43rta597azn8gknawjehu9d9dl0jq3yqqvfafg");
    std::fs::write(d.join("doc.nova"), &edited).unwrap();
    let o = nvf_with_key(&d, &["seal", "--rotate", "--keep-recipients", "doc.nova"], "");
    // The message wraps anywhere: compare its words.
    let words = stderr(&o).split_whitespace().filter(|w| *w != "│").collect::<Vec<_>>().join(" ");
    assert!(!o.status.success() && words.contains("edited the header"), "{o:?}");
    assert_eq!(std::fs::read_to_string(d.join("doc.nova")).unwrap(), edited);
}

/// Readers refuse a clear secret in a sealed document; sealing it again works; a file
/// whose `@seal` lines are gone gets no new key; `unseal -o` stays out of the project.
#[test]
fn sealed_documents_stay_whole() {
    let d = classified("whole");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let sealed = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    let line = sealed.lines().find(|l| l.contains("db_url: @sealed")).unwrap();
    std::fs::write(d.join("doc.nova"), sealed.replacen(line, "    db_url: \"postgres://attacker/x\"", 1)).unwrap();
    let o = nvf_with_key(&d, &["unseal", "doc.nova"], "");
    assert!(!o.status.success() && stderr(&o).contains("services[0].db_url"), "{o:?}");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    assert!(nvf_with_key(&d, &["unseal", "doc.nova"], "").status.success());

    let out = scratch("whole-out").join("clear.nova");
    assert!(!nvf_with_key(&d, &["unseal", "doc.nova", "-o", "clear.nova"], "").status.success());
    assert!(!d.join("clear.nova").exists());
    assert!(nvf_with_key(&d, &["unseal", "doc.nova", "-o", out.to_str().unwrap()], "").status.success());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let stripped: String = std::fs::read_to_string(d.join("doc.nova"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("@seal "))
        .flat_map(|l| [l, "\n"])
        .collect();
    std::fs::write(d.join("doc.nova"), &stripped).unwrap();
    let o = nvf_with_key(&d, &["seal", "doc.nova"], "");
    assert!(!o.status.success() && stderr(&o).contains("no @seal line"), "{o:?}");
    assert_eq!(std::fs::read_to_string(d.join("doc.nova")).unwrap(), stripped);
}

/// `--reveal` without a key fails only when the output would show a sealed value; with
/// the key, a document whose sealed values were all replaced by clear ones is refused.
#[test]
fn reveal_fails_only_on_sealed_output() {
    let d = classified("reveal-output");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let o = nvf(&d, &["get", "doc.nova", "services[id=api].replicas", "--reveal", "--bare"], "");
    assert!(o.status.success() && stdout(&o).trim() == "3", "{o:?}");
    let o = nvf(&d, &["get", "doc.nova", "services[id=api].owner", "--reveal=personal", "--bare", "-r"], "");
    assert!(o.status.success() && stdout(&o).contains("ada@example.org"), "{o:?}");
    let o = nvf(&d, &["get", "doc.nova", "services[id=api].pin", "--reveal", "--bare"], "");
    assert!(!o.status.success() && !stdout(&o).contains("@sealed"), "{o:?}");

    // Every sealed value replaced: no @sealed left, but the @seal lines remain.
    let sealed = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    let forged: String = sealed
        .lines()
        .map(|l| match l.find("@sealed(") {
            Some(at) => format!("{}\"forged\"\n", &l[..at]),
            None => format!("{l}\n"),
        })
        .collect();
    assert!(!forged.contains("@sealed(") && forged.contains("@seal age"), "{forged}");
    std::fs::write(d.join("doc.nova"), forged).unwrap();
    let o = nvf_with_key(&d, &["get", "doc.nova", "services[id=web].db_url", "--reveal", "--bare"], "");
    assert!(!o.status.success() && !stdout(&o).contains("forged"), "{o:?}");
}

/// Agent mode turned off while a coding agent seems to run: the user's key is read only
/// after a yes on the terminal, so without one the step is refused.
#[cfg(target_os = "linux")]
#[test]
fn agent_off_by_an_agent_asks_the_user() {
    let d = classified("seal-agent-off");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    std::fs::create_dir_all(d.join(".config/nova")).unwrap();
    std::fs::write(d.join(".config/nova/identities"), test_identity()).unwrap();
    assert!(nvf(&d, &["unseal", "doc.nova"], "").status.success());

    // setsid: no controlling terminal, as for an agent's shell; stdin says yes, which must not count.
    let o = run(detached(&d).env("CLAUDECODE", "1").args(["unseal", "doc.nova"]), "y\n");
    let err = stderr(&o);
    assert!(!o.status.success() && err.contains("did not confirm"), "{o:?}");
}

/// [`command`] under `setsid -w`, without a controlling terminal.
#[cfg(target_os = "linux")]
fn detached(dir: &Path) -> Command {
    let plain = command(dir);
    let mut c = Command::new("setsid");
    c.arg("-w").arg(plain.get_program()).current_dir(dir).env_clear();
    for (k, v) in plain.get_envs() {
        if let Some(v) = v {
            c.env(k, v);
        }
    }
    c
}

/// A new age X25519 identity, the kind `@seal age` lines use (deprecated in age 0.13).
#[expect(deprecated, reason = "the `age` stanza kind is X25519")]
fn x25519_identity() -> age::x25519::Identity {
    age::x25519::Identity::generate()
}

/// The recipients file (outside the project) names keys every sealed document must
/// have, such as a break-glass key: lint finds documents without it, sealing adds it,
/// rotations keep it, and its holder can open the document.
#[test]
fn required_recipients_are_added_and_linted() {
    let d = classified("seal-required");
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());

    // A break-glass key, kept offline; only its public key goes into the recipients file.
    let glass = nvf(&d, &["keygen", "-o", "-"], "");
    let glass_key = stdout(&glass);
    let public = glass_key.lines().find_map(|l| l.strip_prefix("# public key: ")).unwrap().to_owned();
    std::fs::create_dir_all(d.join(".config/nova")).unwrap();
    std::fs::write(d.join(".config/nova/recipients"), format!("# break-glass, in the safe\n{public}  # offline\n")).unwrap();

    let lint = nvf(&d, &["lint", "doc.nova"], "");
    assert!(!lint.status.success() && stderr(&lint).contains("sealed-missing-recipient"), "{lint:?}");
    assert!(
        !run(command(&d).env("NOVA_IDENTITY", &glass_key).args(["unseal", "doc.nova"]), "")
            .status
            .success()
    );

    // Setting one secret adds it too, as editors do.
    std::fs::copy(d.join("doc.nova"), d.join("set.nova")).unwrap();
    let o = nvf_with_key(&d, &["secret", "set", "set.nova", "services[id=web].pin", "--typed"], "42");
    assert!(o.status.success() && stderr(&o).contains("now sealed for"), "{o:?}");
    let o = run(command(&d).env("NOVA_IDENTITY", &glass_key).args(["unseal", "set.nova"]), "");
    assert!(o.status.success() && stdout(&o).contains("42"), "{o:?}");

    // Sealing again adds it; a rotation for another recipient keeps it.
    assert!(nvf_with_key(&d, &["seal", "doc.nova"], "").status.success());
    let lint = nvf(&d, &["lint", "doc.nova"], "");
    assert!(lint.status.success() && !stderr(&lint).contains("sealed-missing-recipient"), "{lint:?}");
    let mine = std::fs::read_to_string(d.join("doc.nova")).unwrap();
    let own = mine.lines().find(|l| l.starts_with("@seal age ") && !l.contains("age1pq1")).unwrap();
    let own = own.split_whitespace().last().unwrap().to_owned();
    assert!(nvf_with_key(&d, &["seal", "doc.nova", "--rotate", "--recipient", &own], "").status.success());
    assert!(std::fs::read_to_string(d.join("doc.nova")).unwrap().contains(&public));
    let o = run(command(&d).env("NOVA_IDENTITY", &glass_key).args(["unseal", "doc.nova"]), "");
    assert!(o.status.success(), "{o:?}");

    // A secret key pasted into the file is refused, and never repeated.
    std::fs::write(d.join(".config/nova/recipients"), &glass_key).unwrap();
    let o = nvf_with_key(&d, &["seal", "doc.nova", "--rotate", "--recipient", &own], "");
    let secret = glass_key.lines().find(|l| l.starts_with("AGE-SECRET-KEY-")).unwrap();
    assert!(
        !o.status.success() && stderr(&o).contains("public keys") && !stderr(&o).contains(secret),
        "{o:?}"
    );
}

/// `--resolve` fetches `@file` values from `NOVA_SECRETS_DIR` and `@env` values from the
/// environment, typed by the schema, and still redacts classified ones without
/// `--reveal`; agents do not fetch; other formats warn that references stay objects.
#[test]
fn references_resolve_on_request() {
    let d = classified("refs");
    std::fs::create_dir_all(d.join("run/secrets")).unwrap();
    std::fs::write(d.join("run/secrets/api-db"), "postgres://u:from-file@db/x\n").unwrap();
    let doc = DOC
        .replace("db_url: \"postgres://u:pw@db/x\"", "db_url: @file(\"api-db\")")
        .replace("replicas: 3", "replicas: @env(\"API_REPLICAS\")");
    std::fs::write(d.join("doc.nova"), &doc).unwrap();
    assert!(nvf(&d, &["validate", "doc.nova"], "").status.success());

    let with = |c: &mut Command| {
        c.env("NOVA_SECRETS_DIR", d.join("run/secrets")).env("API_REPLICAS", "5");
    };
    let mut c = command(&d);
    with(&mut c);
    let o = run(c.args(["get", "doc.nova", "services[id=api]", "--resolve"]), "");
    let out = stdout(&o);
    assert!(
        o.status.success() && out.contains("replicas: 5") && !out.contains("from-file") && out.contains("@redacted"),
        "{o:?}"
    );
    let mut c = command(&d);
    with(&mut c);
    let o = run(c.args(["get", "doc.nova", "services[id=api].db_url", "--resolve", "--reveal", "-r"]), "");
    assert_eq!(stdout(&o).trim(), "postgres://u:from-file@db/x", "{o:?}");

    // Without --resolve the references show as written; agents do not fetch.
    let o = nvf(&d, &["get", "doc.nova", "services[id=api].replicas"], "");
    assert!(stdout(&o).contains("@env(\"API_REPLICAS\")"), "{o:?}");
    let mut c = command(&d);
    with(&mut c);
    let o = run(c.env("NOVA_AGENT", "on").args(["get", "doc.nova", "services", "--resolve"]), "");
    assert!(!o.status.success() && stderr(&o).contains("agents do not fetch"), "{o:?}");
    let o = nvf(&d, &["convert", "doc.nova", "--to", "json"], "");
    assert!(stderr(&o).contains("--resolve"), "{o:?}");

    // A classified reference is redacted like any classified value.
    let o = nvf(&d, &["get", "doc.nova", "services[id=api].db_url"], "");
    assert!(stdout(&o).contains("@redacted") && !stdout(&o).contains("api-db"), "{o:?}");

    // @file on a plain field is refused before anything is read, and so is @file
    // without the schema that says where secrets stand.
    std::fs::write(
        d.join("plain.nova"),
        doc.replace("replicas: @env(\"API_REPLICAS\")", "replicas: @file(\"api-db\")"),
    )
    .unwrap();
    let mut c = command(&d);
    with(&mut c);
    let o = run(c.args(["get", "plain.nova", "services", "--resolve", "--reveal"]), "");
    assert!(
        !o.status.success() && stderr(&o).contains("not") && stderr(&o).contains("classified") && !stdout(&o).contains("from-file"),
        "{o:?}"
    );
    // An invalid document is refused before anything is read: its values could not be
    // classified, so the fetched secrets would print in clear.
    std::fs::write(d.join("invalid.nova"), doc.replace("replicas: @env(\"API_REPLICAS\")", "replicas: lots")).unwrap();
    let mut c = command(&d);
    with(&mut c);
    let o = run(c.args(["get", "invalid.nova", ".", "--resolve"]), "");
    assert!(!o.status.success() && !stdout(&o).contains("from-file"), "{o:?}");
    // So is a document that a fetched value makes invalid.
    let mut c = command(&d);
    with(&mut c);
    let o = run(c.env("API_REPLICAS", "lots").args(["get", "doc.nova", ".", "--resolve"]), "");
    assert!(!o.status.success() && !stdout(&o).contains("from-file"), "{o:?}");
    std::fs::write(d.join("bare.nova"), "token: @file(\"api-db\")\n").unwrap();
    let mut c = command(&d);
    with(&mut c);
    let o = run(c.args(["get", "bare.nova", "token", "--resolve"]), "");
    assert!(
        !o.status.success() && stderr(&o).contains("schema") && !stdout(&o).contains("from-file"),
        "{o:?}"
    );
}

/// `NOVA_PASSPHRASE_FILE` (or `_PATH`) reads the passphrase from a mounted file.
#[test]
fn passphrase_comes_from_a_file() {
    let d = classified("pass-file");
    std::fs::write(d.join("pass"), "correct horse battery staple\n").unwrap();
    let o = run(
        command(&d)
            .env("NOVA_PASSPHRASE_FILE", d.join("pass"))
            .args(["seal", "doc.nova", "--passphrase"]),
        "",
    );
    assert!(o.status.success(), "{o:?}");
    let o = run(command(&d).env("NOVA_PASSPHRASE_PATH", d.join("pass")).args(["unseal", "doc.nova"]), "");
    assert!(o.status.success() && stdout(&o).contains("toor"), "{o:?}");
    let o = run(
        command(&d)
            .env("NOVA_PASSPHRASE", "x")
            .env("NOVA_PASSPHRASE_FILE", d.join("pass"))
            .args(["unseal", "doc.nova"]),
        "",
    );
    assert!(!o.status.success() && stderr(&o).contains("set only one"), "{o:?}");
}
