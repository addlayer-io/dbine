#!/usr/bin/env python3
"""The text of a release's GitHub page: this version's changelog (English),
then how to download and open the builds. latest.json keeps the changelog
alone (scripts/changelog.py notes).

  release_page_notes.py vX.Y.Z > notes.md

Used by release.yml (a tag run, in `release-page`) and by release-promote.yml,
so both write the same page.
"""

import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent

DOWNLOADS = """
### Downloads

- **Windows**: `-setup.exe` (requires WebView2, included in Windows 10/11), or `DBine_x64-portable.exe` to run DBine without installing it: it keeps the same data as an installed DBine and updates itself.
- **macOS**: `.dmg`; `aarch64` for Apple Silicon, `x64` for Intel.
- **Linux**: `.AppImage` (portable), `.deb` or `.rpm`.
- **Android**: the phone app that pairs with DBine on your computer. Install it from [dbine.com](https://dbine.com/download/android) or with the `-android.apk` below; the first time, Android asks to allow installing apps from that source (the browser or the files app).
- **Linux (Flatpak)**: `.flatpak` (`x86_64` or `aarch64`), for `flatpak install --user ./dbine-….flatpak`; it doesn't update itself. Built by the `flathub` workflow, it appears here a while after the other files.

Version 0.1.4 and later receive it through the automatic update.

- **macOS**: signed with an Apple Developer ID and notarized by Apple, so it opens without warnings.
- **Windows**: the `-setup.exe` installer and `DBine_x64-portable.exe` are signed (Open Source Developer Marcos Panichella, Certum). While the certificate builds its reputation, SmartScreen may still ask for "More info" › "Run anyway".
- Each engine's driver (except SQLite) is downloaded the first time you connect.
"""


def notes(tag):
    version = tag.removeprefix("v")
    changelog = subprocess.run(
        [sys.executable, str(HERE / "changelog.py"), "notes", version, "--lang", "en"],
        check=True, capture_output=True, text=True,
    ).stdout
    return f"DBine {tag} installers.\n\n{changelog}{DOWNLOADS}"


if __name__ == "__main__":
    if len(sys.argv) != 2 or not sys.argv[1].startswith("v"):
        sys.exit("usage: release_page_notes.py vX.Y.Z")
    sys.stdout.write(notes(sys.argv[1]))
