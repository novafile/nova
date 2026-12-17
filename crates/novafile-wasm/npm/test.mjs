// Smoke test of the packed package: build.sh installs the tarball next to this file and runs it.
import { test } from "node:test";
import assert from "node:assert/strict";
import init, { decode, diff, encode, format, fromJson, get, isNovaError, patch, revision, toJson, validate } from "@novafile/nova";

const doc = "# fleet\nservices:\n  - id: api\n    replicas: 5\n";
const schema = "@schema demo@1.0.0\n@root Doc\nrecord Doc:\n  name: string\n  port?: int = 80\n";

/** Calls `fn`, which must throw, and returns the error. */
function thrown(fn) {
  try {
    fn();
  } catch (e) {
    return e;
  }

  assert.fail("expected an error");
}

test("every export works through the package entry", async () => {
  await init();
  assert.match(format(doc), /^# fleet\n/);
  assert.equal(format(doc, "compact"), "services:\n  - id: api\n    replicas: 5\n");
  assert.equal(toJson(doc), '{"services":[{"id":"api","replicas":5}]}');
  assert.match(toJson(doc, { pretty: true }), /\n {2}"services"/);
  assert.equal(revision(fromJson('{"a":1}')), revision("a: 1\n"));
  assert.match(get(doc, "services[id=api].replicas"), /\n5\n$/);
  const target = doc.replace("5", "7");
  assert.equal(revision(patch(doc, diff(doc, target))), revision(target));
  assert.match(validate("name: web\n", schema), /port: 80/);
  const bytes = encode(doc, { canonical: true });
  assert.ok(bytes instanceof Uint8Array);
  assert.equal(revision(decode(bytes)), revision(doc));
});

test("errors are NovaErrors with kind, input, position and issues", () => {
  const syntax = thrown(() => revision("a: 1\nb: [\n"));
  assert.ok(syntax instanceof Error);
  assert.ok(isNovaError(syntax));
  assert.equal(syntax.name, "NovaError");
  assert.equal(syntax.kind, "syntax");
  assert.equal(syntax.input, "src");
  assert.equal(syntax.line, 3);
  assert.equal(typeof syntax.col, "number");
  assert.deepEqual(syntax.issues, []);

  const lossy = thrown(() => toJson("r: 1/3\n", { strict: true }));
  assert.equal(lossy.kind, "lossy");
  assert.deepEqual(lossy.issues.map((i) => i.path), ["r"]);
  assert.match(lossy.message, /rational/);

  const invalid = thrown(() => patch("name: web\n", "@patch\n- name\n", schema));
  assert.equal(invalid.kind, "invalid");
  assert.match(invalid.issues[0].message, /missing required field/);

  const profile = thrown(() => format(doc, "pretty"));
  assert.equal(profile.kind, "argument");
  assert.equal(profile.input, "profile");
  assert.equal(profile.line, undefined);

  // The 0.8.2 call shapes must fail, not silently drop `strict` or `canonical`.
  for (const old of [() => toJson("r: 1/3\n", false, true), () => encode("a: 1\n", true)]) {
    const e = thrown(old);
    assert.equal(e.kind, "argument");
    assert.equal(e.input, "options");
  }

  assert.equal(isNovaError(new Error("other")), false);
  assert.equal(isNovaError(null), false);
});

test("the WebAssembly file is exported for loaders that need its URL", () => {
  assert.match(import.meta.resolve("@novafile/nova/novafile_wasm_bg.wasm"), /novafile_wasm_bg\.wasm$/);
});
