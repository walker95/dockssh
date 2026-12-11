#!/bin/sh
# Builds the release tarball: a static musl binary, the systemd unit, completions,
# install.sh and docs. Run on the build node, from the repository root.
#
#   scripts/build-release.sh            writes dist/dockssh-<version>-linux-x86_64.tar.gz
#
# Needs: cargo, rustup target x86_64-unknown-linux-musl, musl-gcc (for jemalloc's C code).
set -eu

cd "$(dirname "$0")/.."
TARGET=x86_64-unknown-linux-musl
export CC_x86_64_unknown_linux_musl=${CC_x86_64_unknown_linux_musl:-musl-gcc}

VERSION=$(cargo metadata --no-deps --format-version 1 --manifest-path crates/dockssh/Cargo.toml \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])')
NAME="dockssh-$VERSION-linux-x86_64"
OUT="$PWD/dist"
STAGE=$(mktemp -d "${TMPDIR:-/var/tmp}/dockssh-release.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT

cargo build --release --locked -p dockssh --target "$TARGET"
BIN="${CARGO_TARGET_DIR:-target}/$TARGET/release/dockssh"

# A release binary must be fully static.
if ldd "$BIN" 2>&1 | grep -q "not a dynamic executable\|statically linked"; then
  :
else
  echo "build-release: $BIN is not static:" >&2
  ldd "$BIN" >&2 || true
  exit 1
fi

PKG="$STAGE/$NAME"
mkdir -p "$PKG/bin" "$PKG/completions"
cp "$BIN" "$PKG/bin/dockssh"
"$PKG/bin/dockssh" completions bash > "$PKG/completions/dockssh.bash"
"$PKG/bin/dockssh" completions zsh > "$PKG/completions/_dockssh"
"$PKG/bin/dockssh" completions fish > "$PKG/completions/dockssh.fish"
cp packaging/dockssh.service packaging/dockssh.env.example packaging/install.sh "$PKG/"
cp packaging/verify-release.sh packaging/allowed_signers.example "$PKG/"
cp README.md QUICKSTART.md LICENSE CHANGELOG.md "$PKG/"

mkdir -p "$OUT"
tar -C "$STAGE" -czf "$OUT/$NAME.tar.gz" "$NAME"
(cd "$OUT" && sha256sum "$NAME.tar.gz" > SHA256SUMS)

echo "built $OUT/$NAME.tar.gz"
cat "$OUT/SHA256SUMS"
