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

Since 0.8.3, `toJson` and `encode` take an options object instead of booleans, and `profile`
is optional. A boolean in place of the options throws an `argument` error.

## Errors

Every function reports a problem with its input by throwing a `NovaError`: an `Error` with these
extra properties. An argument of the wrong JavaScript type, such as a number for `src`, throws
the `TypeError` of the WebAssembly glue instead.

| Property | Meaning |
| --- | --- |
| `kind` | `syntax`, `schema`, `reference` (the document names another schema), `invalid`, `conflict` (the patch does not apply), `query`, `lossy`, `frame` or `argument` |
| `input` | The argument the error refers to: `src`, `patch`, `schema`, `json`, `query`, `a`, `b`, `bytes`, `profile` or `options` |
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
