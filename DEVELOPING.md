# OpenRegions: the source code

To play, read [README.md](README.md). This page is for people who want to read or build the code.

| Folder | What | Licence |
| :--- | :--- | :--- |
| `plugin/` | `openregions_plugin.dll`, a native plugin for the mod loader Simoder: login, the connection to the server, saving cities | MIT (`LICENSE`) |
| `mods/openscp-save-menu/`, `mods/openscp-market/` | The "Save to server" button and the Market window | GPL-3.0-or-later (`mods/LICENSE`) |
| `mods/openscp-start-window/` | "Log in with Discord" in SimCity's start window, built into the DLL | GPL-3.0-or-later (`mods/LICENSE`) |

## What it does on your PC

- It runs inside the game. It changes a few things in the game's memory so that the game trusts a certificate made
  for that start and asks a list on `127.0.0.1` for its server. It does this only when the bytes at the places it
  uses are those of the one known game version. It does not change the game's files.
- It adds a "Log in with Discord" button to SimCity's start window, by running its own script there.
- To save, it hooks into the game's window messages for a moment and calls the game's own save function.
- It logs you in with Discord in your own browser and talks to the server over verified TLS.
- It writes to `%LOCALAPPDATA%\OpenRegions\plugin`: logs, your login (sealed by Windows) and copies of your cities.
- Other mods in the same game can read the login, because all mods share the game's memory.

## What it sends to the server

- Your cities: by itself while you play, and when you click "Save to server".
- Which mods are on, and fingerprints of Simoder, maps and `.package` mods, with the names of those files and maps.
- What the game itself asks of a server, such as regions, region chat and city names.
- Only if `expansions = on` is set in `plugin.conf` (or built in for players): which expansion packs you own.

`plugin/public_roots.txt` is a selection of root certificates from Mozilla's list, each unchanged.
See `THIRD-PARTY-NOTICES.md`.

## Build

On Windows in Git Bash, with Visual Studio's C++ compiler, Rust with the target `i686-pc-windows-msvc` and a static
32-bit OpenSSL 3.5 (`plugin/build-tools/README.md`):

    OPENSSL_DIR=... sh plugin/build.sh

A build made this way knows no server and contacts nobody without a `plugin.conf` that names one.
To try your own build, make the folder `mods/openregions.plugin` in the game folder, put the DLL in it with a
`mod.toml` made from `plugin/mod.toml.example`, and approve it in the game under Mods, Native DLLs. The two
buttons are built with `python mods/openscp-save-menu/build_package.py --out OpenSCP_SaveMenu.package` and the same
for `openscp-market`; the files go into `SimCityData`.

The test program that stands in for the game, the tests that need it and the project's notes are not part of this
repository, so some comments in the code name files that are not here.
