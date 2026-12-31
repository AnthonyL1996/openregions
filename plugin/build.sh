#!/bin/sh
# Build the plugin (Git Bash). OPENSSL_DIR: a static 32-bit OpenSSL 3.5, see
# build-tools/README.md. OPENREGIONS_SERVER=https://<the server>: a build for players, see README.md.
set -e
cd "$(dirname "$0")"
: "${OPENSSL_DIR:?set OPENSSL_DIR to the static 32-bit OpenSSL, see build-tools/README.md}"
export OPENSSL_DIR OPENSSL_STATIC=1 CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
target=i686-pc-windows-msvc
# The messages of a panic name source files. Without the last three, those tell the folders of this PC.
flags="-Ctarget-feature=+crt-static|-Clink-arg=/IGNORE:4099"
flags="$flags|--remap-path-prefix=$(rustc --print sysroot)=rust"
flags="$flags|--remap-path-prefix=$(cygpath -w "${CARGO_HOME:-$HOME/.cargo}")=cargo"
flags="$flags|--remap-path-prefix=$(cygpath -w "$PWD")=plugin"
CARGO_ENCODED_RUSTFLAGS=$(printf %s "$flags" | tr '|' '\037')
export CARGO_ENCODED_RUSTFLAGS MSYS2_ENV_CONV_EXCL=CARGO_ENCODED_RUSTFLAGS
cargo "${1:-build}" --release --target "$target" --workspace
# Rust's part and OpenSSL's: neither may tell the folders of the PC that built it.
[ "${1:-build}" != build ] ||
    perl build-tools/no_folders.pl "${CARGO_TARGET_DIR:-target}/$target/release/openregions_plugin.dll"
