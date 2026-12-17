// SPDX-License-Identifier: CC0-1.0
// Sealed values in JavaScript (proposal 0012), with the WebAssembly package:
//
//   npm install @novafile/nova
//   NOVA_IDENTITY="$CI_NOVA_KEY" node unseal.mjs app.nova app.novs   # the key from your secret store
//
// The package does no I/O: the script reads the files, unwraps the data key with the
// age identity, and gets the clear document back, typed values checked against the
// schema. A key service (KMS, vault) would unwrap `stanzas(src)[i].body` instead.
import { readFileSync } from "node:fs";
import init, { ageUnwrap, stanzas, toJson, unsealWithKey, validate } from "@novafile/nova";

const [doc, schemaFile] = process.argv.slice(2);
const env = process.env.NOVA_IDENTITY ?? "";
if (!doc || !schemaFile || !env) {
  console.error("usage: NOVA_IDENTITY=<key or identity file> node unseal.mjs DOC.nova SCHEMA.novs");
  process.exit(2);
}

await init();
const src = readFileSync(doc, "utf8");
const schema = readFileSync(schemaFile, "utf8");
// The key itself, or the path of an identity file; never printed.
const identity = env.includes("AGE-SECRET-KEY-") ? env : readFileSync(env, "utf8");

console.log("sealed for:", stanzas(src).map((s) => s.label).join(", "));
const key = ageUnwrap(src, identity);
const clear = unsealWithKey(src, schema, key);
// The application reads the clear text like any NOVA document, here as JSON.
const config = JSON.parse(toJson(validate(clear, schema)));
// Show that the values are there and typed, not the values themselves.
const pin = config.services.find((s) => s.id === "bank").pin;
console.log(`db.password: ${config.db.password.length} characters; bank pin: ${typeof pin}`);
