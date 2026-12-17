// SPDX-License-Identifier: CC0-1.0
// Sealed values in JavaScript (proposal 0012), with the WebAssembly package:
//
//   npm install @novafile/nova
//   NOVA_IDENTITY=~/.config/nova/identities node unseal.mjs app.nova app.novs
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
const identity = env.startsWith("AGE-SECRET-KEY-") ? env : readFileSync(env, "utf8");

console.log("sealed for:", stanzas(src).map((s) => s.label).join(", "));
const key = ageUnwrap(src, identity);
const clear = unsealWithKey(src, schema, key);
// The application reads the clear text like any NOVA document, here as JSON.
const config = JSON.parse(toJson(validate(clear, schema)));
console.log(config.db.password, config.services.find((s) => s.id === "bank").pin);
