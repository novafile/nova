<!-- SPDX-License-Identifier: CC0-1.0 -->
# Sealed values

Secrets in a NOVA document can be stored encrypted in place, so `grep`, `cat` and every
tool or agent that reads files sees ciphertext only ([proposal 0012](https://github.com/novafile/spec/blob/main/proposals/0012-sealed-values.md)).
The schema decides what is sealed: every `@secret` value, and with `--personal` every
`@personal` one. Comments and all other values stay readable, and a sealed `u16` comes
back as an int checked against its type.

| Word | Meaning |
| --- | --- |
| identity | Your secret key file (`AGE-SECRET-KEY-PQ-1…`, post-quantum; older `AGE-SECRET-KEY-1…` keys still work), made by `nvf keygen`. Never commit it |
| recipient | The public half of an identity (`age1pq1…`, about 2000 characters, or `age1…`); safe to share and listed in the file |
| data key | One random key per document; it encrypts the values |
| `@seal` line (stanza) | The data key, wrapped for one recipient |
| classified | A value the schema marks `@secret` or `@personal` |
| `@personal` | Personal data; sealed only with `--personal` |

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
  canonical binary encoding (so the type survives), padded to a multiple of 32 bytes (so
  short secrets do not show their length), encrypted with XChaCha20-Poly1305 under that
  key, with a random nonce: equal secrets do not look equal. The payload starts with a
  cipher suite byte and the data key's id (`k:…`), so a value sealed under another key
  is named as such, and `nvf lint` sees a mix of keys without any key
  (`sealed-key-mismatch`).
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
- **Readers trust the file only so far.** Anyone who can write the file can replace a
  sealed value with a clear one, or the data key with one they hold. Readers refuse a
  clear value where a sealed document seals values, and `nvf` remembers each document's
  data key outside the project (`~/.config/nova/known-keys`): it refuses to seal new
  values under another key until you run `nvf secret trust FILE`, since whoever replaced
  it would read them. Rotation never trusts the header's labels silently.
- **Agents.** In agent mode (`--agent`, or a detected coding agent) `nvf` uses only an
  identity the host put in `NOVA_IDENTITY` (or a passphrase in `NOVA_PASSPHRASE`), never
  the user's identity file, and does not make keys. When agent mode is turned off while a
  coding agent seems to run, `nvf` asks on the terminal before it reads your identity file,
  and refuses without one. This prevents accidents; it does not
  stop an agent that runs as you and wants the key, which can read your files. Agents:
  leave sealed values alone and ask the user (`nvf guide`).

## With the CLI

```sh
nvf keygen                     # writes ~/.config/nova/identities (0600), prints the age1… public key
nvf seal app.nova              # seal every @secret still in clear; or --recipient age1… per person or machine
nvf get app.nova db            # password: @redacted
nvf get app.nova 'services[id=bank]' --reveal      # the clear values; fails without a key
printf %s "$TOKEN" | nvf secret set app.nova 'services[id=stripe].api_token'   # one value, never in a file
nvf secret set app.nova 'services[id=bank].pin' --typed < pin.txt             # non-strings: --typed
nvf edit app.nova              # $EDITOR on a private clear copy outside the project; reseals on exit
nvf unseal app.nova            # the clear document on stdout; -o only outside the project (0600)
nvf seal app.nova --recipient age1…   # give another person or a deploy machine access
nvf seal app.nova --rotate --recipient age1… --recipient age1…   # new data key for exactly these
nvf seal app.nova --rotate --keep-recipients                     # new data key for the header's recipients
nvf secret trust app.nova      # after a teammate rotated: accept the new data key
NOVA_PASSPHRASE="$(cat /run/secrets/nova)" nvf seal app.nova --passphrase   # also unwrappable with a passphrase
nvf lint app.nova              # classified-in-clear: a @secret stored in clear;
                               # sealed-missing-recipient: a required recipient is missing
```

### Joining a team

1. Run `nvf keygen` and send the printed `age1…` public key to someone who can unseal the file.
2. They run `nvf seal app.nova --recipient age1…` and commit; the file gains one `@seal` line.
3. You pull; `nvf get app.nova db --reveal` now works.

To remove someone, rotate for everyone else by name (`--rotate --recipient …`), then rotate
the secrets themselves: they saw the values. Keep at least two recipients, for example a
teammate or an offline backup key: losing the only key loses the values.

### Break-glass and required recipients

Keys every sealed document must have, such as an offline break-glass key, go into the
recipients file: `~/.config/nova/recipients`, or the file `NOVA_RECIPIENTS` names. It
holds public keys only, one per line (`#` starts a comment); a secret key in it is
refused. `nvf` never looks for it in the project, so whether to commit one is your choice.

```sh
nvf keygen -o breakglass.key   # on an offline machine; keep the file in a safe
echo "age1pq1…  # break-glass" >> ~/.config/nova/recipients
nvf seal app.nova              # adds the missing recipients; new keys and rotations include them
nvf lint app.nova              # warns on sealed files without them (CI: set NOVA_RECIPIENTS)
NOVA_IDENTITY="$(cat breakglass.key)" nvf unseal app.nova > /dev/null   # test the break-glass key now and then
```

Lint reads the `@seal` labels, which anyone who can write the file can edit: it finds a
forgotten recipient, and the unseal test proves that the break-glass key really opens it.

### Kubernetes and other platforms

A pod can get its secrets from the platform instead of a key:

```nova
port: @env("PORT")              # any field: an environment variable
db_url: @file("db-url")         # a @secret field: a file in the mounted secret
```

The loader reads only what it is given: `Sources { secrets_dir: Some("/var/run/secrets/app"),
environment: true, .. }` with `from_str_with_sources` in Rust, or `references` and
`resolveReferences` in JavaScript. `nvf get app.nova --resolve` does the same with
`NOVA_SECRETS_DIR`. One trailing newline is dropped and the schema types the text, so
`8080` becomes an int. To keep sealing in the pod instead, mount the age key and set
`NOVA_IDENTITY` to its path, or mount a passphrase and set `NOVA_PASSPHRASE_FILE`.

### Write-only values

Someone who may replace a secret but not read the others (a CI job rotating a token, a
teammate without the key) seals one value without the data key:

```sh
printf %s "$TOKEN" | nvf secret set app.nova 'services[id=stripe].api_token' --write-only --recipient age1…
```

The value is encrypted under a fresh key wrapped for the given recipients, the required
recipients (`NOVA_RECIPIENTS`), and, after you confirm them on the terminal, the
header's. `nvf secret set` does this by itself when none of your keys opens the
document. Readers open it with their age identity; the next `nvf seal` by someone with
the data key turns it into an ordinary sealed value (`nvf lint` hints at that:
`sealed-write-only`). Write-only values are bigger (an age file per recipient) and do not
prove who wrote them.

### Other formats

`nvf convert` to JSON or binary frames keeps sealed values sealed and the `@seal` lines:
JSON gets a `"$seal"` member and `{"$sealed": "…"}` objects, frames a header field. Both
convert back to NOVA text that unseals.

### Merges and CI

A branch that seals a value under the old key, merged after a rotation, merges cleanly in
git but does not decrypt. Run `nvf unseal app.nova > /dev/null` in CI to catch it, and seal
such a value again from its clear value. In CI, put the key in the secret store and pass
it as `NOVA_IDENTITY` (the key text, or a file path); `--reveal` fails without it.

Run the whole round trip with `sh demo.sh` (or `NVF=../../target/debug/nvf sh demo.sh`).
It works in a temporary directory with its own key.

Sealing a file that already held secrets in clear does not remove them from version
control history: `nvf seal` reminds you to rotate them.

## In an application

Rust, with the `seal` feature of `novafile-serde` (or of `novafile`):

```rust
// NOVA_IDENTITY holds the key text here; read the file first if it names one.
let identity = novafile_seal::AgeIdentity::parse(&std::env::var("NOVA_IDENTITY")?)?;
let schema = novafile_schema::parse_schema(&std::fs::read_to_string("app.novs")?)?;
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
NOVA_IDENTITY="$CI_NOVA_KEY" node unseal.mjs app.nova app.novs   # the key from your secret store
```

Keep the identity out of the repository: in a secret mount or the CI secret store. Do not
export it in your shell profile, where every agent you start inherits it.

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
- In the clear tab, classified values are blacked out until you select them
  (`novafile.sealed.blackout`). This only hides them on screen: AI assistants and other
  extensions in the editor can still read the tab's text, so close it when you are done.
- The extension remembers each document's data key and asks before sealing under a new
  one, like `nvf secret trust`.
