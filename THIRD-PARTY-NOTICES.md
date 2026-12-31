# Third-party notices

## Projects in the download

| Project | What we use it for | Licence |
|---|---|---|
| [Simoder](https://github.com/SimCity13-Modders/Simoder) 0.4.1 alpha, by MiamiCenter and other contributors, built by us from their unchanged source (bfe849d) | The mod loader, in the "full" zip as `SimCity\d3d9.dll` | MIT |
| [Simoder-Base](https://github.com/SimCity13-Modders/Simoder-Base) 0.4.1 alpha | In the "full" zip as `mods\simoder.base` | MIT |
| [Simoder-SDK](https://github.com/SimCity13-Modders/Simoder-SDK) | `plugin/src/abi.rs` follows its types and functions | MIT (text below) |
| [OpenSSL](https://github.com/openssl/openssl) | Built into the plugin DLL | Apache-2.0 |
| The Poznań map, by MiamiCenter | In the "full" zip as `mods\simoder.poznan-metropolitan-area`. Map data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright) | In `LICENSE.txt` in the map's folder |
| [certifi](https://github.com/certifi/python-certifi) | Mozilla's root certificates (`plugin/public_roots.txt`), built into the DLL | [MPL-2.0](https://mozilla.org/MPL/2.0/) |

Simoder contains other software, among it the `dbpf`, `rw4`, `sc-map` and `sc-properties` libraries of
[fluffy-open-scp](https://github.com/Fluffy-SC2013/fluffy-open-scp) (MIT) and [Luau](https://github.com/luau-lang/luau)
(MIT). The "full" zip has the whole list in `OpenRegions/licenses/Simoder-THIRD_PARTY_NOTICES.md`.

## Libraries in the plugin DLL

The plugin names these directly: [rust-openssl](https://github.com/sfackler/rust-openssl) (`openssl`, `openssl-sys`),
[foreign-types](https://github.com/sfackler/foreign-types), [serde_json](https://github.com/serde-rs/json),
[flate2](https://github.com/rust-lang/flate2-rs), [toml](https://github.com/toml-rs/toml) and
[windows-sys](https://github.com/microsoft/windows-rs). To build it,
[winresource](https://github.com/BenjaminRi/winresource) is used too. `plugin/Cargo.lock` lists every version, and
`OpenRegions/licenses/inside-the-plugin.txt` in each zip has the licence texts of what is in the DLL.

Parts of Simoder and of fluffy-open-scp are also built into the plugin DLL. `OpenRegions/THIRD-PARTY-LICENSES.txt` in each
zip names everything in the download, with versions.

## Our own two add-ons

The "Save to server" button and the Market window (`OpenSCP_SaveMenu.package`, `OpenSCP_Market.package`) are
GPL-3.0-or-later ([licence](mods/LICENSE)). Their source is in [mods/](mods/). The script for SimCity's start window
(`mods/openscp-start-window/start_window.js`, GPL-3.0-or-later) is built into the plugin DLL.

## MIT licence of Simoder, Simoder-Base and Simoder-SDK

```
MIT License

Copyright (c) 2026 Simoder contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
