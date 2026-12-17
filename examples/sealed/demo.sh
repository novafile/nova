#!/bin/sh
# SPDX-License-Identifier: CC0-1.0
# Sealed values end to end with the nvf CLI (proposal 0012), in a temporary copy of
# this directory and with a throwaway key: your own files and keys are not touched.
#
#   sh demo.sh                              # nvf on PATH
#   NVF=../../target/debug/nvf sh demo.sh   # a local build
set -eu
nvf=${NVF:-nvf}
case $nvf in /*) ;; */*) nvf=$(pwd)/$nvf ;; esac
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$here/app.novs" "$here/app.nova" "$here/nova-catalog.nova" "$work/"
cd "$work"
step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

step "A throwaway identity; a real one lives in ~/.config/nova/identities (nvf keygen)"
"$nvf" keygen -o key.txt
NOVA_IDENTITY=$work/key.txt
export NOVA_IDENTITY

step "Seal: every @secret value is encrypted in place, everything else stays as it is"
"$nvf" seal app.nova
cat app.nova

step "grep finds no secret in the file"
if grep -n -e correct-horse -e sk_test -e 4711 app.nova; then echo "a secret is still in clear" >&2; exit 1; fi
echo "nothing found"

step "Without --reveal, nvf prints placeholders"
"$nvf" get app.nova db

step "With the key, --reveal unseals: the pin comes back as an int, checked against u16"
"$nvf" get app.nova 'services[id=bank]' --reveal

step "Set one secret from stdin: only that value changes in the file"
cp app.nova before.nova
printf %s "rotated-token" | "$nvf" secret set app.nova 'services[id=stripe].api_token'
diff before.nova app.nova || true

step "A ciphertext moved to another place does not decrypt"
pin=$(grep 'pin:' app.nova | sed 's/.*pin: //')
sed "s|^\(  *\)password: .*|\1password: $pin|" app.nova > moved.nova
"$nvf" unseal moved.nova 2>&1 | head -3 || true

step "Without the key the values stay sealed"
NOVA_IDENTITY= XDG_CONFIG_HOME=$work/none "$nvf" get app.nova db.password --reveal 2>&1 || true

step "unseal prints the clear document; it never writes in place"
"$nvf" unseal app.nova
