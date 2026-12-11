#!/bin/sh
# Checks a dockssh release before install: the checksum of the tarball, then the signature
# on the checksum file, against your trusted allowed_signers file.
#
#   verify-release.sh <allowed_signers> <dockssh-VERSION-linux-x86_64.tar.gz>
set -eu

SIGNERS=${1:?usage: verify-release.sh <allowed_signers> <tarball>}
TARBALL=${2:?usage: verify-release.sh <allowed_signers> <tarball>}
DIR=$(cd "$(dirname "$TARBALL")" && pwd)
NAME=$(basename "$TARBALL")

if command -v sha256sum >/dev/null 2>&1; then CHECK="sha256sum -c -"; else CHECK="shasum -a 256 -c -"; fi
(cd "$DIR" && grep " $NAME\$" SHA256SUMS | $CHECK)
ssh-keygen -Y verify -f "$SIGNERS" -I release@dockssh -n dockssh-release \
  -s "$DIR/SHA256SUMS.sig" < "$DIR/SHA256SUMS"
echo "release verified: $NAME"
