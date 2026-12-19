# @novafile/nova

[NOVA](https://novafile.dev/), the Notation for Objects, Values & Agents, for JavaScript and TypeScript.
The functions run the [reference implementation](https://github.com/novafile/nova) compiled to WebAssembly.

```sh
npm install @novafile/nova
```

## Usage

The same code works in browsers, in bundlers such as Vite, and in Node (22 or later) and Bun.
The package has TypeScript declarations.

```js
import init, { get, patch, toJson } from "@novafile/nova";

await init(); // loads the WebAssembly module; does nothing in Node and Bun

const doc = "services:\n  - id: api\n    replicas: 5\n";
get(doc, "services[id=api].replicas");
// "@revision sha256:…\n@scope services[id=api].replicas\n\n5\n"
patch(doc, "@patch\n= services[id=api].replicas: 7\n");
toJson(doc, { pretty: true });
```

In a browser without a bundler, `init()` fetches `novafile_wasm_bg.wasm` next to `novafile_wasm.js`.
Pass a URL, `Response` or bytes to load it from elsewhere: `await init({ module_or_path: url })`.
The file is exported as `@novafile/nova/novafile_wasm_bg.wasm`, for example for Vite's
`import wasmUrl from "@novafile/nova/novafile_wasm_bg.wasm?url"`.

## Functions

Documents go in and out as strings (NOVA text or JSON) or bytes (binary frames), never as
JavaScript objects, so no value loses precision. `profile` is `"human"` (the default),
`"compact"` or `"canonical"` (type `Profile`).

| Function | Returns |
| --- | --- |
| `format(src, profile?)` | The document reformatted; `human` keeps comments and layout |
| `toJson(src, { pretty?, strict? }?)` | JSON; with `strict`, throws a `lossy` error instead of mapping values JSON cannot hold exactly |
| `fromJson(json, profile?)` | NOVA text |
| `get(src, query, profile?)` | The answer to a query such as `services[id=api].{replicas,port}`, with `@revision` and `@scope` |
| `patch(src, patch, schema?)` | The patched document, comments and layout kept; with `schema`, the result must conform |
| `diff(a, b)` | A patch that turns `a` into `b` |
| `validate(src, schema, profile?)` | The document with defaults filled in |
| `revision(src)` | The SHA-256 revision of the document |
| `encode(src, { canonical? }?)` | One binary frame (`Uint8Array`) |
| `decode(bytes, profile?)` | NOVA text of one binary frame |
| `validatePartial(src, schema, profile?)` | Like `validate`, for one configuration layer: fields may be absent, no defaults |
| `merge(lower, upper, profile?)` | `upper` merged over `lower` key by key, with `lower`'s comments and layout |
| `generateKey()` | A new random data key (32 bytes) for sealing |
| `stanzas(src)` | The `@seal` lines of a sealed document, as `{ kind, params, body, label }` objects (type `SealStanza`) |
| `ageWrap(key, recipient)` | A `SealStanza` with `key` wrapped for an age recipient (`age1…`) |
| `ageUnwrap(src, identity)` | The data key of a sealed document, unwrapped with an age identity file's text |
| `sealWithKey(src, schema, key, stanzas?, personal?)` | The document with every `@secret` value sealed, and the given `@seal` lines |
| `unsealWithKey(src, schema, key, identity?)` | The document with its sealed values in clear, without `@seal` lines; the age `identity` opens write-only values |
| `references(src)` | The `@env` and `@file` references of a document, as `env:NAME` and `file:PATH` |
| `resolveReferences(src, schema, fetched)` | The document with each reference replaced by its text in `fetched` (keys as `references` gives them), typed by the schema |

Since 0.8.3, `toJson` and `encode` take an options object instead of booleans, and `profile`
is optional. A boolean in place of the options throws an `argument` error.

## Sealed values

A sealed document stores each `@secret` value encrypted, so the file holds no secret in clear
(proposal 0012). Its data key sits in `@seal` lines, wrapped for each recipient. The calls are
key-level: unwrap the key with `ageUnwrap`, or with your own key service, then unseal.

```js
import { ageUnwrap, unsealWithKey, stanzas } from "@novafile/nova";

const key = ageUnwrap(src, identityFileText);          // or:
const kms = stanzas(src).find((s) => s.kind === "aws-kms");
const key2 = await myKms.decrypt(kms.body);            // 32 bytes
const clear = unsealWithKey(src, schema, key);         // throws a `sealed` error for a wrong key
```

To seal for a key service, wrap the key yourself and pass `{ kind: "aws-kms", params: [["region", region]], body: wrapped, label: keyArn }` (parameters are optional; their order is bound into the wrapped key)
in `sealWithKey`'s stanzas.

## References

`@env("NAME")` and `@file("path")` stand for values your code fetches at load time
(proposal 0013), such as secrets a container platform injects or mounts. The calls do no
I/O: list the references, fetch them, and pass the texts back. One trailing newline is
dropped, and the schema types the text (`8080` becomes an int for a `u16`).

```js
import { readFileSync } from "node:fs";
import { references, resolveReferences } from "@novafile/nova";

const fetched = Object.fromEntries(references(src).map((r) => [r, r.startsWith("env:")
  ? process.env[r.slice(4)]
  : readFileSync(`/var/run/secrets/app/${r.slice(5)}`, "utf8")]));   // file paths are relative, without `..`
const config = resolveReferences(src, schema, fetched);
```

## Errors

Every function reports a problem with its input by throwing a `NovaError`: an `Error` with these
extra properties. An argument of the wrong JavaScript type, such as a number for `src`, throws
the `TypeError` of the WebAssembly glue instead.

| Property | Meaning |
| --- | --- |
| `kind` | `syntax`, `schema`, `reference` (the document names another schema), `invalid`, `conflict` (the patch does not apply), `query`, `lossy`, `frame`, `argument` or `sealed` (a wrong data key, or a changed or moved sealed value) |
| `input` | The argument the error refers to: `src`, `patch`, `schema`, `json`, `query`, `a`, `b`, `bytes`, `profile`, `options` or `fetched` |
| `line`, `col` | 1-based position in that argument, when known |
| `issues` | `{ path, message }` for each problem of an `invalid` or `lossy` error; empty otherwise. `path` uses the syntax `get` takes, such as `services[0].port` |

```ts
import { isNovaError, validate } from "@novafile/nova";

try {
  validate(src, schema);
} catch (e) {
  if (isNovaError(e) && e.kind === "invalid") {
    for (const { path, message } of e.issues) console.log(path, message);
  }
}
```

## Limits

- Classified values (`@secret`, `@personal`) are not redacted, unlike in the `nvf` command.
- Schemas can import only the bundled standard library.

## License

EUPL-1.2 OR MPL-2.0
