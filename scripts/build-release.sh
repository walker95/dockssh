#!/bin/sh
# Builds the release tarball: a static Linux x86_64 (musl) binary, the systemd unit,
# completions, install.sh and docs. Run from the repository root, on Linux or macOS.
#
#   scripts/build-release.sh     writes dist/dockssh-<version>-linux-x86_64.tar.gz and dist/SHA256SUMS
#
# Linux needs: cargo, rustup target x86_64-unknown-linux-musl, musl-gcc (for jemalloc's C code).
# macOS needs: cargo, rustup target x86_64-unknown-linux-musl, zig, cargo-zigbuild:
#   brew install zig && cargo install cargo-zigbuild
set -eu

cd "$(dirname "$0")/.."
TARGET=x86_64-unknown-linux-musl
OS=$(uname -s)
TARGET_DIR=${CARGO_TARGET_DIR:-target}

if [ "$OS" = Darwin ]; then
  command -v cargo-zigbuild >/dev/null 2>&1 || {
    echo "build-release: cargo-zigbuild not found (see the header of this script)" >&2
    exit 1
  }
  CROSS="cargo zigbuild"
else
  export CC_x86_64_unknown_linux_musl=${CC_x86_64_unknown_linux_musl:-musl-gcc}
  CROSS="cargo build"
fi

# Hashes with sha256sum on Linux, shasum on macOS.
sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

VERSION=$(cargo metadata --no-deps --format-version 1 --manifest-path crates/dockssh/Cargo.toml \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])')
NAME="dockssh-$VERSION-linux-x86_64"
OUT="$PWD/dist"
STAGE=$(mktemp -d "${TMPDIR:-/var/tmp}/dockssh-release.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT

$CROSS --release --locked -p dockssh --target "$TARGET"
BIN="$TARGET_DIR/$TARGET/release/dockssh"

# A release binary must be fully static.
if [ "$OS" = Darwin ]; then
  file "$BIN" | grep -q "statically linked" || {
    echo "build-release: $BIN is not static:" >&2; file "$BIN" >&2; exit 1; }
  # The Linux binary cannot run on macOS, so completions come from a native build.
  cargo build --release --locked -p dockssh
  RUN_BIN="$TARGET_DIR/release/dockssh"
else
  if ldd "$BIN" 2>&1 | grep -q "not a dynamic executable\|statically linked"; then
    :
  else
    echo "build-release: $BIN is not static:" >&2
    ldd "$BIN" >&2 || true
    exit 1
  fi
  RUN_BIN="$BIN"
fi

PKG="$STAGE/$NAME"
mkdir -p "$PKG/bin" "$PKG/completions"
cp "$BIN" "$PKG/bin/dockssh"
"$RUN_BIN" completions bash > "$PKG/completions/dockssh.bash"
"$RUN_BIN" completions zsh > "$PKG/completions/_dockssh"
"$RUN_BIN" completions fish > "$PKG/completions/dockssh.fish"
cp packaging/dockssh.service packaging/dockssh.env.example packaging/install.sh "$PKG/"
cp packaging/verify-release.sh packaging/allowed_signers.example "$PKG/"
cp README.md QUICKSTART.md LICENSE CHANGELOG.md "$PKG/"

mkdir -p "$OUT"
# COPYFILE_DISABLE stops BSD tar from adding AppleDouble (._*) files on macOS.
COPYFILE_DISABLE=1 tar -C "$STAGE" -czf "$OUT/$NAME.tar.gz" "$NAME"
(cd "$OUT" && sha256 "$NAME.tar.gz" > SHA256SUMS)

echo "built $OUT/$NAME.tar.gz"
cat "$OUT/SHA256SUMS"
