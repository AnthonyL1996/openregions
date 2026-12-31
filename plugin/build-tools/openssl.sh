#!/bin/sh
# Build the static 32-bit OpenSSL into the folder $1 (Git Bash). See README.md.
set -e
out=${1:?usage: openssl.sh FOLDER}
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/src" "$out"
cat > "$work/Cargo.toml" <<'T'
[package]
name = "openssl-once"
version = "0.0.0"
edition = "2024"
[dependencies]
openssl-sys = { version = "=0.9.118", features = ["vendored"] }
openssl-src = "=300.5.5"
T
cp "$here/openssl.lock" "$work/Cargo.lock"
echo 'fn main() { openssl_sys::init(); }' > "$work/src/main.rs"
export MSYS2_ENV_CONV_EXCL='PERL5LIB;PERL5OPT' PERL5OPT=-MWinPaths PERL5LIB="$here/perl" PERL=perl
export CONFIGURE_INSIST=1 CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
export CARGO_TARGET_DIR="$(cygpath -m "$work")/target"
(cd "$work" && cargo build --locked --release --target i686-pc-windows-msvc)
cp -r "$work"/target/i686-pc-windows-msvc/release/build/openssl-sys*/*/out/openssl-build/install/. "$out/"
# What players get must not tell the folders of this PC, see perl/WinPaths.pm.
env -u PERL5OPT perl "$here/no_folders.pl" -w "$(basename "$work")" -w ossl-modules -w engines-3 -w 'SYS$MANAGER' \
    "$out"/lib/libcrypto*.lib "$out"/lib/libssl*.lib
