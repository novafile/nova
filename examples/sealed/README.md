<!-- SPDX-License-Identifier: CC0-1.0 -->
# Sealed values

Secrets in a NOVA document can be stored encrypted in place, so `grep`, `cat` and every
tool or agent that reads files sees ciphertext only ([proposal 0012](https://github.com/novafile/spec/blob/main/proposals/0012-sealed-values.md)).
The schema decides what is sealed: every `@secret` value, and with `--personal` every
`@personal` one. Comments and all other values stay readable, and a sealed `u16` comes
back as an int checked against its type.

| File | What it is |
| --- | --- |
| [`app.novs`](app.novs) | The schema: `db.password`, `services[].api_token` and `services[].pin` are `@secret`, `on_call` is `@personal` |
| [`app.nova`](app.nova) | The document **before** sealing, with (fake) secrets in clear, as in many repositories today |
| [`nova-catalog.nova`](nova-catalog.nova) | Lets `nvf` find the schema; sealing needs it |
| [`demo.sh`](demo.sh) | The whole round trip with `nvf`, in a temporary copy, with a throwaway key |
| [`unseal.mjs`](unseal.mjs) | Unsealing in JavaScript with [`@novafile/nova`](https://www.npmjs.com/package/@novafile/nova) |
| [`../../crates/novafile-serde/examples/sealed.rs`](../../crates/novafile-serde/examples/sealed.rs) | Sealing, and deserializing the sealed text into typed Rust structs |

## How it works

```
@schema payments@1.0.0
@seal age YWdlLWVuY3J5cHRpb24ub3JnL3Yx… age1x0v8rtvmp7rg5w4m9xt5s3yg8zska6tv4jzwcxwlehe9d30xvv9qq6t3k9

db:
  url: "postgres://db.internal:5432/payments"
  password: @sealed("AfCmippPfvtC3JGyHQpvGmvTtLyuevL8r6MbxHT2UKzfKGLktfc5OaYfoZMevlSY5v1hK…")
services:
  - id: bank
    pin: @sealed("AT8mMEJLeKr3H+ujLfkLhBOqsbRSa48WGIgtHdMa5hCgeHBwQheEFYcXofw=")
```

- **Encryption.** A document has one random 256-bit data key. Each sealed value is its
  canonical binary encoding (so the type survives) encrypted with XChaCha20-Poly1305
  under that key, with a random nonce: equal secrets do not look equal.
- **Place binding.** The associated data is the schema name and the value's stable path
  (`services[id=bank].pin`). A ciphertext copied to another field, service or schema does
  not decrypt. Paths use the `@key` field, so reordering the list changes nothing.
- **Recipients.** Each `@seal` line holds the data key wrapped for one recipient: an
  age public key (`age1…`), a passphrase (`argon2id(m=…,t=…,p=…,salt=…)`), a pre-shared key
  (`psk(id=…)`), or any key service an application plugs in (KMS, vault). The parameters in
  parentheses say how the key was wrapped and are bound into it, so editing them breaks
  unwrapping instead of weakening it. Adding a recipient adds a line; nothing else changes.
- **Decryption.** A reader unwraps the data key with its identity, decrypts each value,
  and validates the clear document against the schema, so a sealed `70000` for a `u16`
  fails like any other invalid value.
- **Agents.** In agent mode (`--agent`, or a detected coding agent) `nvf` uses only an
  identity the host put in `NOVA_IDENTITY` (or a passphrase in `NOVA_PASSPHRASE`), never a
  key file it finds on disk, and does not make keys.

## With the CLI

```sh
nvf keygen                     # writes ~/.config/nova/identities (0600), prints the age1… public key
nvf seal app.nova              # seal every @secret still in clear; or --recipient age1… per person or machine
grep -c correct-horse app.nova # 0
nvf get app.nova db            # password: @redacted
nvf get app.nova 'services[id=bank]' --reveal                    # unsealed: pin: 4711
printf %s "$TOKEN" | nvf secret set app.nova 'services[id=stripe].api_token'   # one value, never in a file
nvf edit app.nova              # $EDITOR on a private clear copy outside the project; reseals on exit
nvf unseal app.nova            # the clear document on stdout; never written in place
nvf seal app.nova --recipient age1…   # give another person or a deploy machine access
nvf seal app.nova --rotate     # new data key, every value re-encrypted
read -rs NOVA_PASSPHRASE; export NOVA_PASSPHRASE
nvf seal app.nova --passphrase # also (or only) unwrappable with the passphrase: @seal argon2id(…)
nvf lint app.nova              # classified-in-clear: a @secret stored in clear
```

Run the whole round trip with `sh demo.sh` (or `NVF=../../target/debug/nvf sh demo.sh`).
It works in a temporary directory with its own key.

Sealing a file that already held secrets in clear does not remove them from version
control history: `nvf seal` reminds you to rotate them.

## In an application

Rust, with the `seal` feature of `novafile-serde` (or of `novafile`):

```rust
let identity = novafile_seal::AgeIdentity::parse(&std::env::var("NOVA_IDENTITY")?)?;
let app: App = novafile_serde::from_str_with_schema_unseal(&text, &schema, &[&identity])?;
```

```sh
cargo run -p novafile-serde --example sealed --features seal
```

JavaScript and TypeScript, with `@novafile/nova` (browsers, Node, Bun, Deno). The package
does no I/O; a key service unwraps `stanzas(src)[i].body` itself and passes the 32 bytes:

```js
const key = ageUnwrap(src, identityText);      // or: await kms.decrypt(stanzas(src)[0].body)
const clear = unsealWithKey(src, schemaText, key);
```

```sh
NOVA_IDENTITY=~/.config/nova/identities node unseal.mjs app.nova app.novs
```

Keep the identity out of the repository: in the environment, a secret mount or the CI
secret store.

## In VS Code

The [NOVA extension](https://marketplace.visualstudio.com/items?itemName=novafile.vscode-novafile)
reads the identity from `NOVA_IDENTITY` or `~/.config/nova/identities`, like `nvf`:

- **NOVA: Seal Secrets** seals every `@secret` still in clear; the `classified-in-clear`
  warning offers it as a quick fix.
- **NOVA: Edit Sealed Values** opens the clear document in a tab that exists only in
  memory. Saving it reseals the file; only changed values get new ciphertexts.
- **NOVA: Set Secret…** (also a quick fix on a sealed value) asks for one value in a
  password box and seals it straight into the file.
- Hovering a sealed value shows its type; with `novafile.sealed.revealInHover` it also
  offers **Reveal**, which shows the clear value once in a dialog.

AI assistants in the editor can read open tabs: close the clear tab when you are done.
