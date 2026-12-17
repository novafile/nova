// Node and Bun entry: loads the module from disk at import time, so init() has nothing left to do.
import { readFileSync } from "node:fs";
import { initSync } from "./novafile_wasm.js";

initSync({ module: readFileSync(new URL("./novafile_wasm_bg.wasm", import.meta.url)) });

export * from "./novafile_wasm.js";

/** Does nothing: the module is ready at import time. Kept so one call sequence works everywhere. */
export default async function init() {}
