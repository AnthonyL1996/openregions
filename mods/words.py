#!/usr/bin/env python3
"""Puts the checked languages of words.json in our in-game scripts.

    python mods/words.py            write the scripts
    python mods/words.py --check    fail when they are not up to date

words.json holds the words of the "Save to server" button, the Market window and the start window, by their English
text. A language goes into the scripts once a native speaker has read it and its "checked" is
true. The scripts follow the language of the game and stay ASCII. Standard library only.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPTS = {"save_menu": HERE / "openscp-save-menu/save_menu.js",
           "market": HERE / "openscp-market/market.js",
           "start_window": HERE / "openscp-start-window/start_window.js"}
LINE = re.compile(r"^  var TALK = \{.*\};$", re.M)


def filled(part: str, script: str, *, every: bool = False) -> str:
    """The script with its words; ``every``: the unread languages too, for a test."""
    words = json.loads((HERE / "words.json").read_text(encoding="utf-8"))
    talk = {lang: doc[part] for lang, doc in words.items() if every or doc["checked"]}
    line = f"  var TALK = {json.dumps(talk, separators=(',', ':'))};"
    text, found = LINE.subn(lambda _match: line, script)
    if found != 1:
        raise ValueError(f"{part}: the line with the words is not there exactly once")
    return text


def main(argv: list[str]) -> int:
    stale = []
    for part, path in SCRIPTS.items():
        old = path.read_text(encoding="utf-8")
        new = filled(part, old)
        if argv == ["--check"]:
            stale += [path.name] if new != old else []
        elif new != old:
            path.write_text(new, encoding="utf-8", newline="\n")
            print(f"{path.name}: written")
    if stale:
        print("run mods/words.py: " + ", ".join(stale))
    return 1 if stale else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
