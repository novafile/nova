// Type check of the published declarations: build.sh runs `tsc --noEmit --strict` on this file
// against the installed tarball. It is never executed. Each @ts-expect-error must stay an error.
import init, {
  ageUnwrap, ageWrap, decode, diff, encode, format, fromJson, generateKey, get, isNovaError, merge, patch, revision,
  references, resolveReferences, sealWithKey, stanzas, toJson, unsealWithKey, validate, validatePartial,
} from "@novafile/nova";
import type { SealStanza } from "@novafile/nova";
import type { EncodeOptions, NovaError, NovaErrorKind, NovaIssue, Profile, ToJsonOptions } from "@novafile/nova";

await init();
const doc: string = "a: 1\n";
const profile: Profile = "compact";

format(doc);
format(doc, profile);
// @ts-expect-error: not a profile
format(doc, "pretty");

const json: ToJsonOptions = { strict: true };
const s1: string = toJson(doc);
const s2: string = toJson(doc, json);
const s3: string = toJson(doc, { pretty: true });
// @ts-expect-error: the 0.8.2 positional booleans
toJson(doc, false, true);

const frame: EncodeOptions = { canonical: true };
const bytes: Uint8Array = encode(doc, frame);
// @ts-expect-error: the 0.8.2 positional boolean
encode(doc, true);
const text: string = decode(bytes, "human");

fromJson("{}");
get(doc, "a");
patch(doc, diff(doc, doc));
patch(doc, "@patch\n", null);
validate(doc, "", "canonical");
revision(doc);
validatePartial(doc, "");
const merged: string = merge(doc, doc, "compact");

const key: Uint8Array = generateKey();
const st: SealStanza = ageWrap(key, "age1…");
const own: SealStanza = { kind: "aws-kms", params: [["region", "eu-central-1"]], body: new Uint8Array(32), label: "arn:aws:kms:…" };
const sealed: string = sealWithKey(doc, "", key, [st, own], true);
const kinds: string[] = stanzas(sealed).map((s) => s.kind);
const clear: string = unsealWithKey(sealed, "", ageUnwrap(sealed, "AGE-SECRET-KEY-1…"));
// @ts-expect-error: the key is bytes, not a string
unsealWithKey(sealed, "", "key");
const refs: string[] = references(doc);
const resolved: string = resolveReferences(doc, "", { "env:PORT": "8080" });
// @ts-expect-error: fetched values are strings
resolveReferences(doc, "", { "env:PORT": 8080 });
// @ts-expect-error: a stanza needs a body
sealWithKey(doc, "", key, [{ kind: "age" }]);

try {
  revision(doc);
} catch (e: unknown) {
  // @ts-expect-error: unknown until narrowed
  e.kind;
  if (isNovaError(e)) {
    const kind: NovaErrorKind = e.kind;
    const input: string = e.input;
    const line: number | undefined = e.line;
    const col: number | undefined = e.col;
    const issues: NovaIssue[] = e.issues;
    const error: NovaError = e;
    const message: string = e.message;
    console.log(kind, input, line, col, issues.map((i) => i.path + i.message), error.name, message);
  }
}

console.log(s1, s2, s3, text);
