# @novafile/nova

[NOVA](https://novafile.dev/), the Notation for Objects, Values & Agents, for JavaScript and TypeScript.
The functions run the [reference implementation](https://github.com/novafile/nova) compiled to WebAssembly.

```sh
npm install @novafile/nova
```

## Usage

The same code works in browsers, in bundlers such as Vite, and in Node (22 or later) and Bun:

```js
import init, { get, patch, toJson } from "@novafile/nova";

await init(); // loads the WebAssembly module; does nothing in Node and Bun

const doc = "services:\n  - id: api\n    replicas: 5\n";
get(doc, "services[id=api].replicas", "human");
// "@revision sha256:…\n@scope services[id=api].replicas\n\n5\n"
patch(doc, "@patch\n= services[id=api].replicas: 7\n");
toJson(doc, true, false);
```

In a browser without a bundler, `init()` fetches `novafile_wasm_bg.wasm` next to `novafile_wasm.js`.
Pass a URL, `Response` or bytes to load it from elsewhere: `await init({ module_or_path: url })`.
The file is exported as `@novafile/nova/novafile_wasm_bg.wasm`, for example for Vite's
`import wasmUrl from "@novafile/nova/novafile_wasm_bg.wasm?url"`.

## Functions

Documents go in and out as strings (NOVA text or JSON) or bytes (binary frames), never as
JavaScript objects, so no value loses precision. `profile` is `"human"`, `"compact"` or
`"canonical"`. A failed call throws an `Error` with the reason.

| Function | Returns |
| --- | --- |
| `format(src, profile)` | The document reformatted; `human` keeps comments and layout |
| `toJson(src, pretty, strict)` | JSON; with `strict`, throws instead of mapping values JSON cannot hold exactly |
| `fromJson(json, profile)` | NOVA text |
| `get(src, query, profile)` | The answer to a query such as `services[id=api].{replicas,port}`, with `@revision` and `@scope` |
| `patch(src, patch, schema?)` | The patched document, comments and layout kept; with `schema`, the result must conform |
| `diff(a, b)` | A patch that turns `a` into `b` |
| `validate(src, schema, profile)` | The document with defaults filled in; throws with one issue per line |
| `revision(src)` | The SHA-256 revision of the document |
| `encode(src, canonical)` | One binary frame (`Uint8Array`) |
| `decode(bytes, profile)` | NOVA text of one binary frame |

## Limits

- Classified values (`@secret`, `@personal`) are not redacted, unlike in the `nvf` command.
- Schemas can import only the bundled standard library.

## License

EUPL-1.2 OR MPL-2.0
