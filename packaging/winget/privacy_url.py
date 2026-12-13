#!/usr/bin/env python3
"""Make sure the default locale manifest of a rendered winget manifest folder
has DBine's privacy policy as `PrivacyUrl`. winget's policy 1.5.1 asks for it
when an app sends data off the device, as DBine's sync and AI providers do.
`komac update` carries it over from the published manifests once it's there;
this adds it when it isn't and corrects it when it differs. komac writes CRLF
files, so the file keeps its own line endings.

    python3 packaging/winget/privacy_url.py <manifests/.../X.Y.Z>
"""

import pathlib
import sys

URL = "https://dbine.com/en/privacy"
# Where it goes when it's missing: after the first of these that is there.
AFTER = ("PublisherSupportUrl:", "PublisherUrl:", "Publisher:")


def with_privacy_url(text: str) -> str:
    nl = "\r\n" if "\r\n" in text else "\n"
    lines = text.splitlines()
    line = f"PrivacyUrl: {URL}"
    at = next((i for i, l in enumerate(lines) if l.startswith("PrivacyUrl:")), None)
    if at is not None:
        lines[at] = line
    else:
        anchor = next(
            (i for key in AFTER for i, l in enumerate(lines) if l.startswith(key)),
            None,
        )
        if anchor is None:
            raise SystemExit("no Publisher line to put PrivacyUrl after")
        lines.insert(anchor + 1, line)
    return nl.join(lines) + (nl if text.endswith(("\n", "\r\n")) else "")


def main() -> None:
    folder = pathlib.Path(sys.argv[1])
    found = False
    for f in sorted(folder.glob("*.yaml")):
        text = f.read_bytes().decode("utf-8")
        kinds = [l.split(":", 1)[1].strip() for l in text.splitlines() if l.startswith("ManifestType:")]
        if kinds != ["defaultLocale"]:
            continue
        found = True
        new = with_privacy_url(text)
        if new != text:
            f.write_bytes(new.encode("utf-8"))
            print(f"{f.name}: PrivacyUrl {URL}")
    if not found:
        raise SystemExit(f"no defaultLocale manifest in {folder}")


if __name__ == "__main__":
    main()
