// Smoke test of the packed package: build.sh installs the tarball next to this file and runs it.
import { test } from "node:test";
import assert from "node:assert/strict";
import init, { decode, diff, encode, format, fromJson, get, patch, revision, toJson, validate } from "@novafile/nova";

const doc = "# fleet\nservices:\n  - id: api\n    replicas: 5\n";
const schema = "@schema demo@1.0.0\n@root Doc\nrecord Doc:\n  name: string\n  port?: int = 80\n";

test("every export works through the package entry", async () => {
  await init();
  assert.match(format(doc, "human"), /^# fleet\n/);
  assert.equal(toJson(doc, false, true), '{"services":[{"id":"api","replicas":5}]}');
  assert.equal(revision(fromJson('{"a":1}', "human")), revision("a: 1\n"));
  assert.match(get(doc, "services[id=api].replicas", "human"), /\n5\n$/);
  const target = doc.replace("5", "7");
  assert.equal(revision(patch(doc, diff(doc, target))), revision(target));
  assert.match(validate("name: web\n", schema, "human"), /port: 80/);
  const bytes = encode(doc, true);
  assert.ok(bytes instanceof Uint8Array);
  assert.equal(revision(decode(bytes, "human")), revision(doc));
});

test("errors are thrown as Error objects", () => {
  assert.throws(() => toJson("r: 1/3\n", false, true), (e) => e instanceof Error && /rational/.test(e.message));
  assert.throws(() => patch("name: web\n", "@patch\n- name\n", schema), /missing required field/);
});

test("the WebAssembly file is exported for loaders that need its URL", () => {
  assert.match(import.meta.resolve("@novafile/nova/novafile_wasm_bg.wasm"), /novafile_wasm_bg\.wasm$/);
});
