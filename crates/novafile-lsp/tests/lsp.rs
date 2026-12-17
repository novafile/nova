//! The language server driven over an in-memory connection: diagnostics, hover,
//! completion, symbols and formatting.

use std::fmt::Write as _;

use lsp_server::{Connection, Message, Notification, Request, RequestId};
use serde_json::{Value, json};
use std::time::Duration;

struct Client {
    conn: Connection,
    next: i32,
}

impl Client {
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = RequestId::from(self.next);
        self.conn
            .sender
            .send(Message::Request(Request::new(id.clone(), method.into(), params)))
            .unwrap();
        loop {
            match self.conn.receiver.recv_timeout(Duration::from_secs(10)).unwrap() {
                Message::Response(r) if r.id == id => return r.response_result.unwrap_or_else(|e| panic!("error: {e:?}")),
                _ => {}
            }
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.conn.sender.send(Message::Notification(Notification::new(method.into(), params))).unwrap();
    }

    fn diagnostics(&self) -> Value {
        loop {
            if let Message::Notification(n) = self.conn.receiver.recv_timeout(Duration::from_secs(10)).unwrap()
                && n.method == "textDocument/publishDiagnostics"
            {
                return n.params["diagnostics"].clone();
            }
        }
    }
}

/// The client end of a session with a server for the test directory `dir`:
/// in-process by default, or over stdio to the command in `NVF_LSP_CMD` (split on
/// whitespace). A `{dir}` in the command is replaced by `dir`, which the server then
/// sees as `/workspace/0` (see [`base`]), as under the VS Code WASI host:
/// `NVF_LSP_CMD="wasmtime run --dir {dir}::/workspace/0 nvf-lsp.wasm"`.
/// The handle finishes once the server has exited.
fn serve(dir: &std::path::Path) -> (Connection, std::thread::JoinHandle<()>) {
    let Ok(cmd) = std::env::var("NVF_LSP_CMD") else {
        let (server, client) = Connection::memory();
        return (client, std::thread::spawn(move || novafile_lsp::run(server).unwrap()));
    };
    let cmd = cmd.replace("{dir}", &dir.display().to_string());
    let mut args = cmd.split_whitespace();
    let mut command = std::process::Command::new(args.next().expect("NVF_LSP_CMD is empty"));
    command.args(args);
    spawn(command)
}

/// The client end of a session with the server process `command`, which
/// speaks LSP on stdin and stdout. The handle finishes once it has exited.
fn spawn(mut command: std::process::Command) -> (Connection, std::thread::JoinHandle<()>) {
    let (server, client) = Connection::memory();
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let sender = server.sender;
    std::thread::spawn(move || {
        while let Some(m) = Message::read(&mut stdout).unwrap() {
            if sender.send(m).is_err() {
                break;
            }
        }
    });
    let mut stdin = child.stdin.take().unwrap();
    let h = std::thread::spawn(move || {
        for m in &server.receiver {
            let exit = matches!(&m, Message::Notification(n) if n.method == "exit");
            m.write(&mut stdin).unwrap();
            if exit {
                break;
            }
        }
        drop(stdin);
        assert!(child.wait().unwrap().success(), "server exited with an error");
    });
    (client, h)
}

/// The `file:` URI under which the server sees the test directory `dir`.
fn base(dir: &std::path::Path) -> String {
    if std::env::var("NVF_LSP_CMD").is_ok_and(|c| c.contains("{dir}")) {
        "file:///workspace/0".into()
    } else {
        format!("file://{}", dir.display())
    }
}

const SCHEMA: &str = include_str!("../../../examples/infrastructure.novs");
const DOC: &str = include_str!("../../../examples/infrastructure.nova");

fn start() -> (Client, std::thread::JoinHandle<()>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-{}-{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("infrastructure.novs"), SCHEMA).unwrap();
    let (client, h) = serve(&dir);
    let mut c = Client { conn: client, next: 0 };
    let root = base(&dir);
    c.request(
        "initialize",
        json!({"capabilities": {}, "rootUri": root, "workspaceFolders": [{"uri": root, "name": "t"}]}),
    );
    c.notify("initialized", json!({}));
    (c, h, dir)
}

fn open(c: &Client, uri: &str, text: &str) {
    c.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "nova", "version": 1, "text": text}}),
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one end-to-end session exercising every feature in order")]
fn end_to_end() {
    let (mut c, server, dir) = start();
    let uri = format!("{}/infra.nova", base(&dir));

    // A valid document: no diagnostics.
    open(&c, &uri, DOC);
    assert_eq!(c.diagnostics(), json!([]));

    // Schema violation: reported at the value, using the workspace schema.
    let bad = DOC.replace("port: 3000", "port: 0");
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"text": bad}]}),
    );
    let d = c.diagnostics();
    assert_eq!(d.as_array().unwrap().len(), 1, "{d}");
    assert!(
        d[0]["message"].as_str().unwrap().starts_with("services[1].port: 0 is outside @range(1..65535)"),
        "{d}"
    );
    let line = bad.lines().position(|l| l.contains("port: 0")).unwrap();
    assert_eq!(d[0]["range"]["start"], json!({"line": line, "character": 4}));

    // Syntax error.
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 3}, "contentChanges": [{"text": "a: b: c\n"}]}),
    );
    let d = c.diagnostics();
    assert_eq!(d[0]["code"], "nova::syntax");
    assert_eq!(d[0]["range"]["start"], json!({"line": 0, "character": 4}));

    // Back to the valid document for hover, symbols and completion.
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 4}, "contentChanges": [{"text": DOC}]}),
    );
    c.diagnostics();
    let line = DOC.lines().position(|l| l.contains("port: 3000")).unwrap();
    let hover = c.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": 11}}),
    );
    let md = hover["contents"]["value"].as_str().unwrap();
    assert!(
        md.contains("**`services[1].port`** · int") && md.contains("`Port` = `u16 @range(1..65535)`"),
        "{md}"
    );

    let syms = c.request("textDocument/documentSymbol", json!({"textDocument": {"uri": uri}}));
    let names: Vec<&str> = syms.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["environment", "region", "deployed_at", "services"]);
    let services = &syms[3]["children"];
    assert_eq!(services[1]["name"], "[1] api");

    // Completion of missing fields inside a service, and of enum variants.
    let mut text = DOC.to_string();
    text.push_str("  - id: new\n    \n");
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 5}, "contentChanges": [{"text": text}]}),
    );
    c.diagnostics();
    let last = text.lines().count() - 1;
    let items = c.request(
        "textDocument/completion",
        json!({"textDocument": {"uri": uri}, "position": {"line": last, "character": 4}}),
    );
    let labels: Vec<&str> = items.as_array().unwrap().iter().map(|i| i["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["image", "port", "replicas", "enabled", "tags"]);

    let text2 = DOC.replace("region: eu-central-1\n", "region: eu-central-1\nstatus: \n");
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 6}, "contentChanges": [{"text": text2}]}),
    );
    c.diagnostics();
    let status_line = text2.lines().position(|s| s.starts_with("status:")).unwrap();
    let items = c.request(
        "textDocument/completion",
        json!({"textDocument": {"uri": uri}, "position": {"line": status_line, "character": 8}}),
    );
    let labels: Vec<&str> = items.as_array().unwrap().iter().map(|i| i["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["active", "draining", "!failed(string)"]);

    // Formatting keeps comments.
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 7}, "contentChanges": [{"text": DOC.replace("region: eu-central-1", "region:   eu-central-1")}]}),
    );
    c.diagnostics();
    let edits = c.request(
        "textDocument/formatting",
        json!({"textDocument": {"uri": uri}, "options": {"tabSize": 2, "insertSpaces": true}}),
    );
    let new_text = edits[0]["newText"].as_str().unwrap();
    assert!(
        new_text.contains("region: eu-central-1\n") && new_text.contains("# a string until the schema resolves it"),
        "{edits}"
    );
    let plain = format!("{}/plain.nova", base(&dir));
    open(&c, &plain, "b:   1\na: [1,2]\n");
    c.diagnostics();
    let edits = c.request(
        "textDocument/formatting",
        json!({"textDocument": {"uri": plain}, "options": {"tabSize": 2, "insertSpaces": true}}),
    );
    assert_eq!(edits[0]["newText"], "b: 1\na: [1, 2]\n");

    // Patch files get patch diagnostics.
    let patch = format!("{}/x.patch", base(&dir));
    open(&c, &patch, "@patch\nreplicas: 1\n");
    let d = c.diagnostics();
    assert_eq!(d[0]["code"], "nova::patch::syntax");

    // Columns after emoji count UTF-16 units: the `]` sits at unit 14.
    let emoji = format!("{}/y.patch", base(&dir));
    open(&c, &emoji, "@patch\n+ k: \"éé😀😀\" ]\n");
    let d = c.diagnostics_for(&emoji);
    assert_eq!(d[0]["range"]["start"], json!({"line": 1, "character": 14}), "{d}");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// Without a workspace folder (an editor opening loose files), a document still
/// validates against the schema in its own directory.
#[test]
fn schema_next_to_a_loose_file() {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-loose-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("infrastructure.novs"), SCHEMA).unwrap();
    let (client, h) = serve(&dir);
    let mut c = Client { conn: client, next: 0 };
    c.request("initialize", json!({"capabilities": {}}));
    c.notify("initialized", json!({}));

    let uri = format!("{}/infra.nova", base(&dir));
    open(&c, &uri, &DOC.replace("port: 3000", "port: 0"));
    let d = c.diagnostics();
    assert_eq!(d.as_array().unwrap().len(), 1, "{d}");
    assert!(d[0]["message"].as_str().unwrap().starts_with("services[1].port: 0 is outside"), "{d}");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    h.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

impl Client {
    /// The next diagnostics published for `uri`, skipping those for other documents.
    fn diagnostics_for(&self, uri: &str) -> Value {
        loop {
            if let Message::Notification(n) = self.conn.receiver.recv_timeout(Duration::from_secs(10)).unwrap()
                && n.method == "textDocument/publishDiagnostics"
                && n.params["uri"] == uri
            {
                return n.params["diagnostics"].clone();
            }
        }
    }
}

/// A syntax error at a multibyte character gets a range on character
/// boundaries instead of killing the server.
#[test]
fn syntax_error_at_a_multibyte_character() {
    let (mut c, server, dir) = start();
    let uri = format!("{}/nbsp.nova", base(&dir));
    open(&c, &uri, "a: 1\n\u{a0}b: 2\n");
    let d = c.diagnostics();
    assert_eq!(d[0]["code"], "nova::syntax", "{d}");
    assert_eq!(d[0]["range"]["start"]["line"], 1, "{d}");

    // Still answering.
    c.request("textDocument/documentSymbol", json!({"textDocument": {"uri": uri}}));
    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// Saving or closing a schema re-reads it from disk and revalidates open documents.
#[test]
fn schema_reloads_on_save_and_close() {
    let (mut c, server, dir) = start();
    let uri = format!("{}/infra.nova", base(&dir));
    let schema = format!("{}/infrastructure.novs", base(&dir));
    let relaxed = SCHEMA.replace("u16 @range(1..65535)", "u16 @range(0..65535)");
    open(&c, &uri, &DOC.replace("port: 3000", "port: 0"));
    assert_eq!(c.diagnostics().as_array().unwrap().len(), 1);

    // Saved from another editor: the disk copy is read again.
    std::fs::write(dir.join("infrastructure.novs"), &relaxed).unwrap();
    c.notify("textDocument/didSave", json!({"textDocument": {"uri": schema}}));
    assert_eq!(c.diagnostics_for(&uri), json!([]));

    // Closing an unsaved strict edit falls back to the relaxed disk copy.
    open(&c, &schema, SCHEMA);
    assert_eq!(c.diagnostics_for(&uri).as_array().unwrap().len(), 1);
    c.notify("textDocument/didClose", json!({"textDocument": {"uri": schema}}));
    assert_eq!(c.diagnostics_for(&uri), json!([]));

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// A document validates against the schema next to it, even when a newer schema of
/// the same name sits elsewhere in the workspace (here: a deliberately broken fixture
/// that narrows `port` to `u8`, like the spec's conformance suite has).
#[test]
fn nearest_schema_wins_over_a_newer_one_elsewhere() {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-near-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("examples")).unwrap();
    std::fs::create_dir_all(dir.join("fixtures/broken")).unwrap();
    std::fs::write(dir.join("examples/infrastructure.novs"), SCHEMA).unwrap();
    let broken = SCHEMA
        .replace("@schema infrastructure@1.0.0", "@schema infrastructure@1.1.0")
        .replace("port: Port", "port: u8");
    std::fs::write(dir.join("fixtures/broken/new.novs"), broken).unwrap();

    let (client, h) = serve(&dir);
    let mut c = Client { conn: client, next: 0 };
    let root = base(&dir);
    c.request(
        "initialize",
        json!({"capabilities": {}, "rootUri": root, "workspaceFolders": [{"uri": root, "name": "t"}]}),
    );
    c.notify("initialized", json!({}));

    open(&c, &format!("{}/examples/infra.nova", base(&dir)), DOC);
    assert_eq!(c.diagnostics(), json!([]));

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    h.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// URIs that name no local file (`untitled:`, or `vscode-vfs:` outside any mounted
/// folder) are served from memory without touching the file system.
#[test]
fn non_file_uris() {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-vfs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (client, h) = serve(&dir);
    let mut c = Client { conn: client, next: 0 };
    let vfs = "vscode-vfs://github/o/r";
    c.request(
        "initialize",
        json!({"capabilities": {}, "rootUri": vfs, "workspaceFolders": [{"uri": vfs, "name": "r"}]}),
    );
    c.notify("initialized", json!({}));

    let schema = format!("{vfs}/infrastructure.novs");
    open(&c, &schema, SCHEMA);
    c.notify("textDocument/didSave", json!({"textDocument": {"uri": schema}}));
    let doc = format!("{vfs}/infra.nova");
    open(&c, &doc, DOC);
    // A schema open under a non-file URI has no path to match against, so is not used.
    let d = c.diagnostics_for(&doc);
    assert!(d[0]["message"].as_str().unwrap().starts_with("no schema in the workspace"), "{d}");
    open(&c, "untitled:Untitled-1", "a: b: c\n");
    assert_eq!(c.diagnostics_for("untitled:Untitled-1")[0]["code"], "nova::syntax");
    c.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": doc}, "position": {"line": 0, "character": 0}}),
    );

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    h.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// Fields typed with string literals complete to those strings, quoted where needed.
#[test]
fn literal_types_complete() {
    let (mut c, server, dir) = start();
    let schema = format!("{}/ops.novs", base(&dir));
    open(
        &c,
        &schema,
        "@schema ops@1.0.0\n@root R\nrecord R:\n  op?: \"=\" | \">=\" | int | \"#t\"\n  one?: \"total-time\"\n",
    );
    let uri = format!("{}/ops.nova", base(&dir));
    open(&c, &uri, "@schema ops@1.0.0\nop: \n");
    c.diagnostics_for(&uri);
    let complete = |c: &mut Client, line: u32, ch: u32| -> Vec<(String, String)> {
        let items = c.request(
            "textDocument/completion",
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": ch}}),
        );
        items
            .as_array()
            .unwrap()
            .iter()
            .map(|i| (i["label"].as_str().unwrap().to_owned(), i["insertText"].as_str().unwrap().to_owned()))
            .collect()
    };
    let got = complete(&mut c, 1, 4);
    let want = [("=", "\"=\""), (">=", "\">=\""), ("#t", "\"#t\"")];
    assert_eq!(got, want.map(|(a, b)| (a.to_owned(), b.to_owned())));

    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"text": "@schema ops@1.0.0\none: to\n"}]}),
    );
    c.diagnostics_for(&uri);
    assert_eq!(complete(&mut c, 1, 7), [("total-time".to_owned(), "total-time".to_owned())]);

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// The schema scan does not follow symlinks: links to `.` would multiply the
/// work, and a link out of the workspace would load schemas from elsewhere.
#[cfg(unix)]
#[test]
fn schema_scan_ignores_symlinks() {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-links-{}", std::process::id()));
    let outside = std::env::temp_dir().join(format!("novafile-lsp-outside-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("sec.novs"), "@schema sec@1.0.0\n@root R\nrecord R:\n  a: int\n").unwrap();
    for i in 0..5 {
        std::os::unix::fs::symlink(".", dir.join(format!("l{i}"))).unwrap();
    }

    std::os::unix::fs::symlink(&outside, dir.join("linked")).unwrap();
    std::os::unix::fs::symlink(outside.join("sec.novs"), dir.join("sec.novs")).unwrap();

    let started = std::time::Instant::now();
    let (client, h) = serve(&dir);
    let mut c = Client { conn: client, next: 0 };
    let root = base(&dir);
    c.request(
        "initialize",
        json!({"capabilities": {}, "rootUri": root, "workspaceFolders": [{"uri": root, "name": "t"}]}),
    );
    c.notify("initialized", json!({}));
    open(&c, &format!("{root}/doc.nova"), "@schema sec@1.0.0\na: oops\n");
    let d = c.diagnostics();
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
    assert_ne!(d[0]["code"], "nova::invalid", "validated against a schema outside the workspace: {d}");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    h.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
    std::fs::remove_dir_all(outside).ok();
}

/// Large documents: diagnostics with many findings and the outline stay linear.
#[test]
fn large_documents_stay_fast() {
    let (mut c, server, dir) = start();
    let uri = format!("{}/big.nova", base(&dir));
    let mut text = String::new();
    for i in 0..20_000 {
        let _ = writeln!(text, "keyNumber{i}: {i}");
    }

    text.push_str("items:\n");
    for i in 0..4_000 {
        let _ = writeln!(text, "  - id: x{i}\n    n: {i}");
    }

    let started = std::time::Instant::now();
    open(&c, &uri, &text);
    let d = c.diagnostics_for(&uri);
    assert!(d.as_array().unwrap().len() >= 20_000);
    let symbols = c.request("textDocument/documentSymbol", json!({"textDocument": {"uri": uri}}));
    assert_eq!(symbols.as_array().unwrap().len(), 20_001);
    assert!(started.elapsed() < Duration::from_secs(15), "took {:?}", started.elapsed());

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// With a project catalog, a document's schema comes from the catalog's sources
/// only; files elsewhere in the workspace and conflicting versions are reported.
#[test]
fn project_catalog_decides_the_schema() {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-catalog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("schemas")).unwrap();
    std::fs::create_dir_all(dir.join("stray")).unwrap();
    std::fs::write(dir.join("nova-catalog.nova"), "schemas:\n  - path: schemas/\n").unwrap();
    std::fs::write(dir.join("schemas/a.novs"), "@schema acme.test/a@1.0.0\n@root R\nrecord R:\n  n: int\n").unwrap();
    // Outside the catalog: the workspace heuristic would have used it.
    std::fs::write(dir.join("stray/b.novs"), "@schema acme.test/b@1.0.0\n@root R\nrecord R:\n  n: int\n").unwrap();

    let (client, server) = serve(&dir);
    let mut c = Client { conn: client, next: 0 };
    let root = base(&dir);
    c.request(
        "initialize",
        json!({"capabilities": {}, "rootUri": root, "workspaceFolders": [{"uri": root, "name": "t"}]}),
    );
    c.notify("initialized", json!({}));

    let doc_a = format!("{root}/a.nova");
    open(&c, &doc_a, "@schema acme.test/a@1.0.0\nn: x\n");
    assert_eq!(c.diagnostics_for(&doc_a)[0]["code"], "nova::invalid");

    let doc_b = format!("{root}/b.nova");
    open(&c, &doc_b, "@schema acme.test/b@1.0.0\nn: 1\n");
    assert_eq!(c.diagnostics_for(&doc_b)[0]["code"], "nova::schema::missing");

    // A second file with other content for the same version is a conflict.
    std::fs::write(dir.join("schemas/a2.novs"), "@schema acme.test/a@1.0.0\n@root R\nrecord R:\n  n: string\n").unwrap();
    c.notify("textDocument/didSave", json!({"textDocument": {"uri": format!("{root}/schemas/a2.novs")}}));
    let d = c.diagnostics_for(&doc_a);
    assert_eq!(d[0]["code"], "nova::schema::reference", "{d}");
    assert!(d[0]["message"].as_str().unwrap().contains("conflict"), "{d}");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// Without a project catalog, a catalog named in `NOVA_CATALOG` still decides the
/// schema, as it does for `nvf validate`.
#[test]
fn nova_catalog_is_used_without_a_project_catalog() {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-envcat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("shared")).unwrap();
    std::fs::create_dir_all(dir.join("work")).unwrap();
    std::fs::write(dir.join("shared/cat.nova"), "schemas:\n  - path: s.novs\n").unwrap();
    std::fs::write(dir.join("shared/s.novs"), "@schema acme.test/s@1.0.0\n@root R\nrecord R:\n  n: int\n").unwrap();

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_nvf-lsp"));
    command.env("NOVA_CATALOG", dir.join("shared/cat.nova"));
    let (client, server) = spawn(command);
    let mut c = Client { conn: client, next: 0 };
    let root = format!("file://{}", dir.join("work").display());
    c.request(
        "initialize",
        json!({"capabilities": {}, "rootUri": root, "workspaceFolders": [{"uri": root, "name": "t"}]}),
    );
    c.notify("initialized", json!({}));
    let doc = format!("{root}/d.nova");
    open(&c, &doc, "@schema acme.test/s@1.0.0\nn: x\n");
    assert_eq!(c.diagnostics_for(&doc)[0]["code"], "nova::invalid");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// The markdown of the hover at `line`:`character` of `uri`.
fn hover_text(c: &mut Client, uri: &str, line: u32, character: u32) -> String {
    let hover = c.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}),
    );
    hover["contents"]["value"].as_str().unwrap_or_default().to_owned()
}

/// Hovers and the outline show `@redacted` for a classified value (proposal 0009),
/// also while the document is invalid, and no values for a document whose schema
/// is not found.
#[test]
fn classified_values_are_redacted() {
    let (mut c, server, dir) = start();
    let root = base(&dir);
    let schema = format!("{root}/sec.novs");
    open(
        &c,
        &schema,
        "@schema acme.test/sec@1.0.0\n@root Config\n\ntype Token = string @secret\n\nrecord Config:\n  user: string @id(1)\n  token: Token @id(2)\n  creds?: Creds @id(3)\n\nrecord Creds:\n  login: string @id(1)\n  password: Token @id(2)\n",
    );
    assert_eq!(c.diagnostics_for(&schema), json!([]));

    let doc = format!("{root}/sec.nova");
    for (text, invalid) in [
        ("@schema acme.test/sec@1.0.0\nuser: ann\ntoken: hunter2\n", false),
        ("@schema acme.test/sec@1.0.0\nuser: 1\ntoken: hunter2\n", true),
    ] {
        open(&c, &doc, text);
        // The secret is in clear, so `classified-in-clear` warns, without the value.
        let d = c.diagnostics_for(&doc);
        assert_eq!(d.to_string().contains("nova::invalid"), invalid, "{d}");
        assert!(
            d.to_string().contains("classified-in-clear") != invalid && !d.to_string().contains("hunter2"),
            "{d}"
        );
        let md = hover_text(&mut c, &doc, 2, 9);
        assert!(md.contains("@redacted") && md.contains("@secret") && !md.contains("hunter2"), "{md}");
        let symbols = c.request("textDocument/documentSymbol", json!({"textDocument": {"uri": doc}}));
        assert!(!symbols.to_string().contains("hunter2"), "{symbols}");
    }

    // A secret in a flow record of an invalid document, and an invalid secret.
    open(
        &c,
        &doc,
        "@schema acme.test/sec@1.0.0\nuser: 1\ntoken: 12345\ncreds: {login: a, password: hunter2}\n",
    );
    let d = c.diagnostics_for(&doc);
    assert!(d.to_string().contains("nova::invalid") && !d.to_string().contains("12345"), "{d}");
    let md = hover_text(&mut c, &doc, 3, 2);
    assert!(md.contains("login") && !md.contains("hunter2"), "{md}");

    let lost = format!("{root}/lost.nova");
    open(&c, &lost, "@schema acme.test/none@1.0.0\ntoken: hunter2\n");
    let md = hover_text(&mut c, &lost, 1, 9);
    assert!(md.contains("not shown") && !md.contains("hunter2"), "{md}");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// A schema that imports the bundled standard library links without a catalog,
/// and a hover on an imported name shows its definition; an import that does not
/// resolve is an error (proposal 0008).
#[test]
fn schema_imports_link() {
    let (mut c, server, dir) = start();
    let root = base(&dir);
    let schema = format!("{root}/ids.novs");
    open(
        &c,
        &schema,
        "@schema acme.test/ids@1.0.0\n@import novafile.dev/std@0.1.0 as std\n@root R\n\nrecord R:\n  id: std.Uuid @id(1)\n",
    );
    assert_eq!(c.diagnostics_for(&schema), json!([]));
    let md = hover_text(&mut c, &schema, 5, 9);
    assert!(md.contains("type std.Uuid = string") && md.contains("novafile.dev/std@0.1.0"), "{md}");

    // A name after a multibyte character in a comment.
    let comment = format!("{root}/comment.novs");
    open(&c, &comment, "@schema acme.test/c@1.0.0\n@root R\n# see §R\nrecord R:\n  n: int @id(1)\n");
    c.diagnostics_for(&comment);
    let md = hover_text(&mut c, &comment, 2, 7);
    assert!(md.contains("record R"), "{md}");

    let bad = format!("{root}/bad.novs");
    open(
        &c,
        &bad,
        "@schema acme.test/bad@1.0.0\n@import acme.test/nope@1.0.0 as nope\n@root R\n\nrecord R:\n  id: nope.Id @id(1)\n",
    );
    let d = c.diagnostics_for(&bad);
    assert_eq!(d[0]["code"], "nova::schema", "{d}");
    assert!(d[0]["message"].as_str().unwrap().contains("acme.test/nope"), "{d}");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

/// A hover shows the documentation of the field and of its type (#34).
#[test]
fn hover_shows_documentation() {
    let (mut c, server, dir) = start();
    let root = base(&dir);
    let schema = format!("{root}/docs.novs");
    open(
        &c,
        &schema,
        "@schema acme.test/docs@1.0.0\n@root Config\n\nrecord Config:\n  # Where the data lives.\n  db: Db @id(1)\n\n# A database connection.\nrecord Db:\n  url: string @id(1)\n",
    );
    assert_eq!(c.diagnostics_for(&schema), json!([]));

    let doc = format!("{root}/docs.nova");
    open(&c, &doc, "@schema acme.test/docs@1.0.0\ndb:\n  url: x\n");
    let md = hover_text(&mut c, &doc, 1, 1);
    assert!(md.contains("Where the data lives.") && md.contains("A database connection."), "{md}");

    // In the schema file, the definition shows with its documentation.
    let md = hover_text(&mut c, &schema, 5, 7);
    assert!(md.contains("# A database connection.\nrecord Db:"), "{md}");

    c.request("shutdown", Value::Null);
    c.notify("exit", Value::Null);
    server.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

impl Client {
    /// The error message of a request that must fail.
    fn request_err(&mut self, method: &str, params: Value) -> String {
        self.next += 1;
        let id = RequestId::from(self.next);
        self.conn
            .sender
            .send(Message::Request(Request::new(id.clone(), method.into(), params)))
            .unwrap();
        loop {
            match self.conn.receiver.recv_timeout(Duration::from_secs(10)).unwrap() {
                Message::Response(r) if r.id == id => return r.response_result.expect_err("the request should fail").message,
                _ => {}
            }
        }
    }
}

/// Sealing from the editor (proposal 0012): the lint and its quick fix, sealing,
/// unsealing, resealing an edited clear copy, setting and revealing one secret.
#[test]
#[expect(clippy::too_many_lines, reason = "one session through every sealing request")]
fn sealed_values() {
    let dir = std::env::temp_dir().join(format!("novafile-lsp-sealed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("app.novs"), include_str!("../../../examples/sealed/app.novs")).unwrap();
    let clear = include_str!("../../../examples/sealed/app.nova");
    let (client, server) = serve(&dir);
    let mut c = Client { conn: client, next: 0 };
    let root = base(&dir);
    let init = c.request(
        "initialize",
        json!({"capabilities": {}, "rootUri": root, "workspaceFolders": [{"uri": root, "name": "t"}], "initializationOptions": {"sealCommands": true}}),
    );
    assert_eq!(init["capabilities"]["experimental"]["novaSeal"], 1);
    c.notify("initialized", json!({}));
    let uri = format!("{root}/app.nova");
    let secrets = ["correct-horse-battery-staple", "sk_test_not_a_real_token", "bank-demo-token", "4711"];

    // The lint uses the schema; its messages name paths, never values.
    open(&c, &uri, clear);
    let d = c.diagnostics();
    let lint: Vec<&Value> = d
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["code"] == "nova::lint::classified-in-clear")
        .collect();
    assert_eq!(lint.len(), 4, "{d}");
    assert!(secrets.iter().all(|s| !d.to_string().contains(s)), "{d}");

    // Quick fixes on the password line, for the client's commands.
    let password = clear.lines().position(|l| l.contains("password:")).unwrap();
    let range = json!({"start": {"line": password, "character": 0}, "end": {"line": password, "character": 0}});
    let actions = c.request(
        "textDocument/codeAction",
        json!({"textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": []}}),
    );
    let titles: Vec<&str> = actions.as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Seal the secrets of this document", "Set secret `db.password`…"]);
    assert_eq!(actions[1]["command"]["arguments"], json!([uri, "db.password"]));
    // None on personal data, which this document does not seal.
    let on_call = clear.lines().position(|l| l.contains("phone:")).unwrap();
    let range = json!({"start": {"line": on_call, "character": 0}, "end": {"line": on_call, "character": 0}});
    let actions = c.request(
        "textDocument/codeAction",
        json!({"textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": []}}),
    );
    assert_eq!(actions, json!([]));

    // Seal: no secret left, comments kept.
    let (identity, _) = novafile_seal::AgeIdentity::generate();
    let r = c.request("nova/seal", json!({"uri": uri, "text": clear, "identity": identity}));
    assert_eq!(r["sealed"], 4);
    let sealed = r["text"].as_str().unwrap().to_owned();
    assert!(sealed.contains("@seal age ") && sealed.contains("# Before sealing"), "{sealed}");
    assert!(secrets.iter().all(|s| !sealed.contains(s)), "{sealed}");

    // The recipients file's keys (a break-glass key) get the data key too, and a secret
    // key pasted into it is refused without being repeated.
    let (glass, glass_public) = novafile_seal::AgeIdentity::generate();
    let r = c.request(
        "nova/seal",
        json!({"uri": uri, "text": clear, "identity": identity, "recipients": format!("# break glass\n{glass_public}\n")}),
    );
    let with_glass = r["text"].as_str().unwrap();
    assert_eq!(with_glass.matches("@seal age ").count(), 2, "{with_glass}");
    let r = c.request("nova/unseal", json!({"uri": uri, "text": with_glass, "identity": glass}));
    assert!(r["text"].as_str().unwrap().contains("4711"), "{r}");
    let r = c.request_err("nova/seal", json!({"uri": uri, "text": clear, "identity": identity, "recipients": identity}));
    assert!(r.contains("public keys") && !r.contains("AGE-SECRET-KEY-"), "{r}");

    // The open document is now sealed: no lint, and the hover names the type.
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"text": sealed}]}),
    );
    let d = c.diagnostics();
    assert!(!d.to_string().contains("classified-in-clear"), "{d}");
    let pin_line = sealed.lines().position(|l| l.contains("pin:")).unwrap();
    let pin_at = json!({"line": pin_line, "character": 10});
    let hover = c.request("textDocument/hover", json!({"textDocument": {"uri": uri}, "position": pin_at}));
    let md = hover["contents"]["value"].as_str().unwrap();
    assert!(md.contains("· sealed") && md.contains("`u16 @secret`"), "{md}");
    let classified = c.request("nova/classified", json!({"uri": uri, "text": sealed}));
    assert!(
        classified
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["path"] == "services[1].pin" && m["sealed"] == true),
        "{classified}"
    );

    // Unseal: the typed clear document, without @seal lines.
    let r = c.request("nova/unseal", json!({"uri": uri, "text": sealed, "identity": identity}));
    let key_id = r["keyId"].as_str().unwrap().to_owned();
    let opened = r["text"].as_str().unwrap();

    // The clear document's classified values, with ranges, so an editor can hide them.
    let marks = c.request("nova/classified", json!({"uri": uri, "text": opened}));
    let pin = marks.as_array().unwrap().iter().find(|m| m["path"] == "services[1].pin").unwrap();
    let range = &pin["range"];
    let pin_line = opened.lines().nth(usize::try_from(range["start"]["line"].as_u64().unwrap()).unwrap()).unwrap();
    let (from, to) = (range["start"]["character"].as_u64().unwrap(), range["end"]["character"].as_u64().unwrap());
    assert_eq!(&pin_line[usize::try_from(from).unwrap()..usize::try_from(to).unwrap()], "4711", "{pin}");
    assert!(
        !opened.contains("@seal ") && opened.contains("pin: 4711") && opened.contains("correct-horse-battery-staple"),
        "{opened}"
    );

    // Reseal an edited clear copy: only the edited value changes.
    let edited = opened.replace("correct-horse-battery-staple", "new-password");
    let r = c.request("nova/reseal", json!({"uri": uri, "text": sealed, "clear": edited, "identity": identity}));
    let resealed = r["text"].as_str().unwrap();
    let changed: Vec<(&str, &str)> = sealed.lines().zip(resealed.lines()).filter(|(a, b)| a != b).collect();
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert!(changed[0].1.trim_start().starts_with("password: @sealed("), "{changed:?}");

    // Set one secret, typed by the schema, then reveal it.
    let r = c.request(
        "nova/setSecret",
        json!({"uri": uri, "text": resealed, "identity": identity, "path": "services[id=bank].pin", "value": "1234"}),
    );
    let set = r["text"].as_str().unwrap();
    assert!(!set.contains("1234"), "{set}");
    let r = c.request("nova/reveal", json!({"uri": uri, "text": set, "identity": identity, "position": pin_at}));
    assert_eq!(r, json!({"path": "services[1].pin", "value": "1234", "keyId": key_id}));

    // A write under another key than the client knows is refused: whoever swapped it
    // would read the new value.
    let e = c.request_err(
        "nova/setSecret",
        json!({"uri": uri, "text": set, "identity": identity, "path": "services[id=bank].pin", "value": "1", "keyId": "k:other"}),
    );
    assert!(e.contains("not the one you last used"), "{e}");
    let r = c.request(
        "nova/setSecret",
        json!({"uri": uri, "text": set, "identity": identity, "path": "services[id=bank].pin", "value": "1", "keyId": key_id}),
    );
    assert_eq!(r["keyId"], json!(key_id));

    // Failures: another identity, an unclassified path, a value that is not a u16.
    let (stranger, _) = novafile_seal::AgeIdentity::generate();
    let e = c.request_err("nova/unseal", json!({"uri": uri, "text": set, "identity": stranger}));
    assert!(e.contains("no identity unwraps") || e.contains("does not"), "{e}");
    let e = c.request_err(
        "nova/setSecret",
        json!({"uri": uri, "text": set, "identity": identity, "path": "db.user", "value": "x"}),
    );
    assert!(e.contains("not classified"), "{e}");
    let e = c.request_err(
        "nova/setSecret",
        json!({"uri": uri, "text": set, "identity": identity, "path": "services[id=bank].pin", "value": "secret-pin"}),
    );
    assert!(!e.contains("secret-pin"), "{e}");

    c.request("shutdown", json!(null));
    c.notify("exit", json!(null));
    server.join().unwrap();
}
