#!/bin/sh
# Builds the @novafile/nova npm package, packs it, and runs test.mjs against the installed tarball.
# Output: target/npm/package (the package directory) and target/npm/novafile-nova-VERSION.tgz.
set -eu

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
cp "$here/test.mjs" "$out/smoke/"
(cd "$out/smoke" && npm init -y >/dev/null && npm install --no-audit --no-fund "../novafile-nova-$version.tgz" && node --test test.mjs)
