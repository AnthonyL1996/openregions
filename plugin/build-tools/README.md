# The 32-bit OpenSSL for the plugin

The plugin needs a static 32-bit OpenSSL 3.5. It is built once (about 5 minutes) and named by
`OPENSSL_DIR`. No administrator rights and no installs: Visual Studio's C compiler, Rust with the
target `i686-pc-windows-msvc`, and the Perl of Git for Windows.

That Perl is made for Unix paths. `perl/` holds small stand-ins that make it write Windows paths
in OpenSSL's makefile, and empty ones for three modules it lacks. `WinPaths.pm` also takes the folders of the
building PC out of OpenSSL: do not leave it out for a build that goes to players, also not with Strawberry Perl.
`no_folders.pl` looks for such folders at the end of `openssl.sh`, and in the DLL at the end of `build.sh`.

    sh build-tools/openssl.sh /d/some/folder/openssl-x86
    export OPENSSL_DIR=D:/some/folder/openssl-x86
    sh build.sh          # the DLL
    sh build.sh test     # unit tests

There is no `nasm` here, so OpenSSL is built without assembler code. That is slower but complete.
The version is pinned in `openssl.sh` (3.5.5, on 2026-12-28 the newest 3.5 that `openssl-src` has). **Take the newest 3.5.x
before this goes to players.** `openssl.lock` pins everything else that builds it: with a new
version, make it again with `cargo generate-lockfile` on the `Cargo.toml` in `openssl.sh`. Licence: Apache-2.0; its text has to go along with the DLL.
