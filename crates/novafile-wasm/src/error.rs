//! Errors of the exports, and their JavaScript form `NovaError`.
//!
//! Each library error maps to one [`Error`] with a [`ErrorKind`], the name of the
//! argument it refers to, an optional position in that argument, and the issues of a
//! validation or a lossy conversion. JavaScript receives it as an `Error` object whose
//! `name` is `NovaError`, with these values as extra properties.

use novafile_patch::PatchError;
use novafile_schema::SchemaError;
use novafile_text::ParseError;
use wasm_bindgen::prelude::*;

/// What went wrong. JavaScript sees it as `NovaError.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The text of an argument is malformed: a document, a patch or JSON.
    Syntax,
    /// The schema text does not parse, or its references do not resolve.
    Schema,
    /// The document or the patch names a schema that the given schema cannot read.
    Reference,
    /// The document does not conform to the schema.
    Invalid,
    /// The patch does not apply: a stale base revision, a failed test or a failed operation.
    Conflict,
    /// The query is malformed or matches nothing.
    Query,
    /// A strict conversion to JSON loses information.
    Lossy,
    /// The bytes are not one valid binary frame.
    Frame,
    /// An argument has a value that the function does not accept, such as an unknown profile.
    Argument,
    /// A sealed value or data key does not open: wrong key, a changed or moved
    /// ciphertext, or a malformed `@seal` line (proposal 0012).
    Sealed,
}

impl ErrorKind {
    /// Returns the name that JavaScript sees in `NovaError.kind`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax => "syntax",
            Self::Schema => "schema",
            Self::Reference => "reference",
            Self::Invalid => "invalid",
            Self::Conflict => "conflict",
            Self::Query => "query",
            Self::Lossy => "lossy",
            Self::Frame => "frame",
            Self::Argument => "argument",
            Self::Sealed => "sealed",
        }
    }
}

/// One problem at a path in a value: a validation issue or a lossy JSON mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// Path of the value in NOVA path syntax; `.` for the root, empty if unknown.
    pub path: String,
    /// What is wrong at the path.
    pub message: String,
}

/// Error of an export. JavaScript receives it as a thrown `NovaError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub kind: ErrorKind,
    /// Name of the argument that the error refers to, for example `src` or `patch`.
    pub input: &'static str,
    /// The full error text, as the library crates write it.
    pub message: String,
    /// 1-based line in `input`, if known.
    pub line: Option<usize>,
    /// 1-based column in `input`, counted in characters, if known.
    pub col: Option<usize>,
    /// The issues of a validation or a lossy conversion; empty for other errors.
    pub issues: Vec<Issue>,
}

impl Error {
    /// Makes an error without a position or issues.
    pub(crate) fn new(kind: ErrorKind, input: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            input,
            message: message.into(),
            line: None,
            col: None,
            issues: Vec::new(),
        }
    }

    /// Adds a position. A `line` of 0 means "not known", as in the library errors.
    fn at(mut self, line: usize, col: Option<usize>) -> Self {
        if line > 0 {
            self.line = Some(line);
            self.col = col.filter(|&c| c > 0);
        }

        self
    }

    /// Maps a syntax error in the NOVA text of `input`.
    pub(crate) fn parse(input: &'static str, e: &ParseError) -> Self {
        Self::new(ErrorKind::Syntax, input, e.to_string()).at(e.line, Some(e.col))
    }

    /// Maps an error in the schema text.
    pub(crate) fn schema(e: &SchemaError) -> Self {
        Self::new(ErrorKind::Schema, "schema", e.to_string()).at(e.line, None)
    }

    /// Maps the issues of a failed validation of `input`.
    pub(crate) fn invalid(input: &'static str, issues: &[novafile_schema::Issue]) -> Self {
        let issues: Vec<Issue> = issues
            .iter()
            .map(|i| Issue {
                path: i.path.to_string(),
                message: i.message.clone(),
            })
            .collect();

        let message = join(issues.iter().map(|i| format!("{}: {}", i.path, i.message)));
        Self::with_issues(ErrorKind::Invalid, input, message, issues)
    }

    /// Maps an error of sealing or unsealing `input`.
    pub(crate) fn seal(input: &'static str, e: novafile_seal::Error) -> Self {
        match e {
            novafile_seal::Error::Invalid(issues) => Self::invalid(input, &issues),
            e => Self::new(ErrorKind::Sealed, input, e.to_string()),
        }
    }

    /// Maps the losses of a strict conversion to JSON.
    ///
    /// The JSON adapter writes paths as `.key[i]` segments; the issues use the NOVA path
    /// syntax of the validation issues (`key[i]`, `.` for the root). The message keeps
    /// the adapter's text.
    pub(crate) fn lossy(warnings: &[novafile_json::Warning]) -> Self {
        let issues = warnings
            .iter()
            .map(|w| Issue {
                // shortcut: keys are not re-quoted, so a key with spaces or dots reads differently than in `get`; quote them if a caller needs exact paths.
                path: match w.path.strip_prefix('.').unwrap_or(&w.path) {
                    "" => ".".into(),
                    p => p.to_owned(),
                },
                message: w.message.clone(),
            })
            .collect();

        Self::with_issues(ErrorKind::Lossy, "src", join(warnings.iter().map(ToString::to_string)), issues)
    }

    /// Maps a patch error.
    ///
    /// `issues` are the validation issues that the schema check found, if any. A
    /// failed validation without them keeps its messages as issues without a path.
    pub(crate) fn patch(e: PatchError, issues: Vec<Issue>) -> Self {
        let message = e.to_string();
        match e {
            PatchError::Syntax { line, col, .. } => Self::new(ErrorKind::Syntax, "patch", message).at(line, Some(col)),
            PatchError::Op { line, .. } => Self::new(ErrorKind::Conflict, "patch", message).at(line, None),
            PatchError::StaleBase { .. } | PatchError::Scope(_) => Self::new(ErrorKind::Conflict, "patch", message),
            PatchError::Invalid(messages) if issues.is_empty() => Self {
                issues: messages
                    .into_iter()
                    .map(|m| Issue {
                        path: String::new(),
                        message: m,
                    })
                    .collect(),
                ..Self::new(ErrorKind::Invalid, "src", message)
            },
            PatchError::Invalid(_) => Self {
                issues,
                ..Self::new(ErrorKind::Invalid, "src", message)
            },
        }
    }

    /// Makes an error with `issues` and a `message` that lists them.
    fn with_issues(kind: ErrorKind, input: &'static str, message: String, issues: Vec<Issue>) -> Self {
        Self {
            issues,
            ..Self::new(kind, input, message)
        }
    }
}

impl From<Error> for JsValue {
    fn from(e: Error) -> Self {
        let js = js_sys::Error::new(&e.message);
        js.set_name("NovaError");
        set(&js, "kind", &e.kind.as_str().into());
        set(&js, "input", &e.input.into());
        if let Some(line) = e.line {
            set(&js, "line", &line.into());
        }

        if let Some(col) = e.col {
            set(&js, "col", &col.into());
        }

        let issues: js_sys::Array = e.issues.iter().map(issue_object).collect();
        set(&js, "issues", &issues);
        js.into()
    }
}

/// Returns `true` if `value` is an error that an export of this package threw.
///
/// It checks the `name` property, so it also works across two copies of the package.
#[wasm_bindgen(js_name = isNovaError, unchecked_return_type = "value is NovaError")]
#[must_use]
pub fn is_nova_error(#[wasm_bindgen(unchecked_param_type = "unknown")] value: &JsValue) -> bool {
    value.is_object() && js_sys::Reflect::get(value, &"name".into()).ok().and_then(|n| n.as_string()).as_deref() == Some("NovaError")
}

/// Joins messages into one text, one message per line.
fn join(lines: impl Iterator<Item = String>) -> String {
    lines.collect::<Vec<_>>().join("\n")
}

/// Makes the JavaScript object `{ path, message }` for an issue.
fn issue_object(issue: &Issue) -> js_sys::Object {
    let obj = js_sys::Object::new();
    set(&obj, "path", &issue.path.as_str().into());
    set(&obj, "message", &issue.message.as_str().into());
    obj
}

/// Sets the property `key` of a new, plain JavaScript object.
fn set(target: &JsValue, key: &str, value: &JsValue) {
    js_sys::Reflect::set(target, &key.into(), value).expect("a new Error or Object accepts properties: it is not frozen and has no setters");
}
