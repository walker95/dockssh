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

(cd "$DIR" && grep " $NAME\$" SHA256SUMS | sha256sum -c -)
ssh-keygen -Y verify -f "$SIGNERS" -I release@dockssh -n dockssh-release \
  -s "$DIR/SHA256SUMS.sig" < "$DIR/SHA256SUMS"
echo "release verified: $NAME"
