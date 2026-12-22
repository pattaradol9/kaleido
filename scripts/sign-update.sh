#!/usr/bin/env bash
# Writes the signed manifest that Kaleido checks before it installs a release by itself (see
# src/update/signed.rs): sign-update.sh <version> <folder of release files>. The private key, an
# Ed25519 PEM, comes in KALEIDO_UPDATE_KEY. Needs OpenSSL 3 and sha256sum.
set -euo pipefail

version=$1
dist=$2
manifest=kaleido-update.txt
: "${KALEIDO_UPDATE_KEY:?set it to the update signing key}"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
(umask 077 && printf '%s\n' "$KALEIDO_UPDATE_KEY" >"$work/key.pem")

# A key the apps don't know would publish a release that none of them installs.
source="$(dirname "${BASH_SOURCE[0]}")/../src/update/signed.rs"
expected=$(sed -n 's/^const PUBLIC_KEY: &str = "\([0-9a-f]*\)";$/\1/p' "$source")
actual=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n')
if [[ -z "$expected" || "$actual" != "$expected" ]]; then
    echo "KALEIDO_UPDATE_KEY does not match the public key in src/update/signed.rs" >&2
    exit 1
fi

rm -f "$dist/$manifest" "$dist/$manifest.sig"
{
    echo "kaleido $version"
    (cd "$dist" && sha256sum -- *)
} >"$work/$manifest"
openssl pkeyutl -sign -rawin -inkey "$work/key.pem" -in "$work/$manifest" -out "$dist/$manifest.sig"
cp "$work/$manifest" "$dist/$manifest"
