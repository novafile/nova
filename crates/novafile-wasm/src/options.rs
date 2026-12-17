//! TypeScript declarations that wasm-bindgen cannot derive, and the option objects
//! that JavaScript passes to [`to_json_js`](crate::to_json_js) and
//! [`encode_js`](crate::encode_js).
//!
//! The option objects are plain JavaScript objects. Rust reads their properties
//! through getters and treats a missing property as `false`.

use wasm_bindgen::prelude::*;

/// Types that the generated `.d.ts` refers to, declared once for the whole package.
#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r#"
/** Output layout: `human` keeps comments and layout, `compact` is for machines and LLMs, `canonical` is deterministic. */
export type Profile = "human" | "compact" | "canonical";

/** Options of `toJson`. */
export interface ToJsonOptions {
  /** Indent the JSON. Default `false`. */
  pretty?: boolean;
  /** Throw a `lossy` error instead of mapping a value that JSON cannot hold exactly. Default `false`. */
  strict?: boolean;
}

/** Options of `encode`. */
export interface EncodeOptions {
  /** Write a deterministic frame: no string dedupe and no record tables. Default `false`. */
  canonical?: boolean;
}

/** The data key of a sealed document, wrapped for one recipient: one `@seal` line. */
export interface SealStanza {
  /** Which key service unwraps it: `age`, `psk`, or a name of your own such as `aws-kms`. Lowercase letters, digits and `-`. */
  kind: string;
  /**
   * The mechanism's parameters, in order, such as `[["id", "deploy"]]` for `psk(id=deploy)`.
   * The order is part of the wrapped key's associated data: keep it.
   */
  params?: [string, string][];
  /** The wrapped key; only its key service can read it. */
  body: Uint8Array;
  /** Who it is for, such as a public key or a key ARN. For people; not used to unwrap. */
  label?: string;
}

/** What went wrong in a call. */
export type NovaErrorKind =
  "syntax" | "schema" | "reference" | "invalid" | "conflict" | "query" | "lossy" | "frame" | "argument" | "sealed";

/** One problem at a path in a value. */
export interface NovaIssue {
  /** Path in NOVA path syntax, as `get` takes it (`a[0].x`); `.` for the root, empty if unknown. */
  path: string;
  message: string;
}

/** The error that every function of this package throws. Test for it with `isNovaError`. */
export interface NovaError extends Error {
  name: "NovaError";
  kind: NovaErrorKind;
  /** Name of the argument that the error refers to: `src`, `patch`, `schema`, `json`, `query`, `a`, `b`, `bytes`, `profile` or `options`. */
  input: string;
  /** 1-based line in `input`, if known. */
  line?: number;
  /** 1-based column in `input`, if known. */
  col?: number;
  /** Issues of a validation (`invalid`) or a strict conversion (`lossy`); empty otherwise. */
  issues: NovaIssue[];
}
"#;

#[wasm_bindgen]
extern "C" {
    /// The options object of `toJson`, typed as `ToJsonOptions`.
    #[wasm_bindgen(typescript_type = "ToJsonOptions")]
    pub type ToJsonOptions;

    /// Reads `pretty`; `None` if it is absent, `null` or `undefined`.
    #[wasm_bindgen(method, getter)]
    pub fn pretty(this: &ToJsonOptions) -> Option<bool>;

    /// Reads `strict`; `None` if it is absent, `null` or `undefined`.
    #[wasm_bindgen(method, getter)]
    pub fn strict(this: &ToJsonOptions) -> Option<bool>;

    /// The options object of `encode`, typed as `EncodeOptions`.
    #[wasm_bindgen(typescript_type = "EncodeOptions")]
    pub type EncodeOptions;

    /// Reads `canonical`; `None` if it is absent, `null` or `undefined`.
    #[wasm_bindgen(method, getter)]
    pub fn canonical(this: &EncodeOptions) -> Option<bool>;
}
