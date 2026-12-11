#!/bin/sh
# Signs the release checksums with an SSH key (ssh-keygen -Y sign, OpenSSH 8.0+).
# Writes dist/SHA256SUMS and dist/SHA256SUMS.sig. Keep the private key offline.
#
#   scripts/sign-release.sh <private-key>
set -eu

KEY=${1:?usage: sign-release.sh <private-key>}
cd "$(dirname "$0")/../dist"

sha256sum dockssh-*.tar.gz > SHA256SUMS
ssh-keygen -Y sign -f "$KEY" -n dockssh-release SHA256SUMS
echo "signed dist/SHA256SUMS -> dist/SHA256SUMS.sig"
