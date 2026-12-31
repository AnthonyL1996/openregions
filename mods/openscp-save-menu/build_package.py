#!/usr/bin/env python3
"""Build OpenSCP_SaveMenu.package, the add-on file that holds save_menu.js.

    python mods/openscp-save-menu/build_package.py [--out FILE]

The game's in-city page loads every script resource of the add-on group, so
nothing of the game's is replaced. The Market window's file is loaded beside
this one: each has a file name and a resource name of its own. The file is a
DBPF version 3 archive with one uncompressed resource. Same input, same bytes.
Standard library only; `build()` returns the bytes for other tools.
"""

import argparse
import hashlib
import struct
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
FILE_NAME = "OpenSCP_SaveMenu.package"
TYPE_SCRIPT = 0x67771F5C
GROUP_ADD_ON = 0xA31E060F
RESOURCE_NAME = "openscp_save_menu"
HEADER_SIZE = 0x60


def name_hash(name: str) -> int:
    """The game's id of a resource name: 32-bit FNV-1 of the lower-case name."""
    value = 0x811C9DC5
    for byte in name.lower().encode("ascii"):
        value = (value * 0x01000193 & 0xFFFFFFFF) ^ byte
    return value


def pack(script: bytes) -> bytes:
    size = len(script)
    # Index: flags (the third key field is the same for all), that field, then
    # type, group, instance, offset, size on disk (top bit set), size, not
    # compressed, committed.
    index = struct.pack("<2I", 4, 0) + struct.pack(
        "<6I2H", TYPE_SCRIPT, GROUP_ADD_ON, name_hash(RESOURCE_NAME),
        HEADER_SIZE, size | 1 << 31, size, 0, 1)
    header = bytearray(HEADER_SIZE)
    header[:4] = b"DBPF"
    for offset, value in ((0x04, 3), (0x24, 1), (0x2C, len(index)), (0x3C, 3),
                          (0x40, HEADER_SIZE + size)):
        struct.pack_into("<I", header, offset, value)
    return bytes(header) + script + index


def build() -> bytes:
    script = (HERE / "save_menu.js").read_bytes().replace(b"\r\n", b"\n")
    script.decode("ascii")  # the page's character set is not ours to choose
    return pack(script)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=HERE / "out" / FILE_NAME)
    out = parser.parse_args().out
    data = build()
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(data)
    print(f"{out}\n{len(data)} bytes, SHA-256 {hashlib.sha256(data).hexdigest()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
