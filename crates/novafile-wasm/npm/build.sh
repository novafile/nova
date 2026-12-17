#!/bin/sh
# Builds the @novafile/nova npm package, packs it, and checks the installed tarball:
# test.mjs runs under node --test, and types.ts must type-check under tsc --strict.
# Output: target/npm/package (the package directory) and target/npm/novafile-nova-VERSION.tgz.
set -eu

# The TypeScript that checks the declarations; bump it deliberately.
TYPESCRIPT_VERSION=7.0.2

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
out="$root/target/npm"
pkg="$out/package"

rm -rf "$out"
wasm-pack build "$here/.." --release --target web --no-pack --out-dir "$pkg" -- --locked
# wasm-pack writes a .gitignore with `*`, which npm pack would honor.
rm -f "$pkg/.gitignore"

cp "$here/package.json" "$here/README.md" "$here/node.js" "$pkg/"
cp -L "$root/LICENSE-EUPL" "$root/LICENSE-MPL" "$pkg/"
# The version comes from the workspace, the single source that cargo-release bumps.
version=$(cargo pkgid --manifest-path "$root/Cargo.toml" -p novafile-wasm | sed 's/.*[#@]//')
(cd "$pkg" && npm pkg set version="$version")
(cd "$out" && npm pack ./package)

mkdir "$out/smoke"
cp "$here/test.mjs" "$here/types.ts" "$out/smoke/"
cd "$out/smoke"
npm init -y >/dev/null
npm pkg set type=module >/dev/null
npm install --no-audit --no-fund "typescript@$TYPESCRIPT_VERSION" "../novafile-nova-$version.tgz"
node --test test.mjs
npx --no-install tsc --noEmit --strict --target es2022 --module nodenext --moduleResolution nodenext types.ts
