#!/usr/bin/env python3
"""The portable Windows exe of a release, `DBine_x64-portable.exe`
(docs/distribution.md): the release's own `dbine.exe`, shipped without an
installer, which updates itself from the `windows-x86_64-portable` entry of
latest.json (src-tauri/src/portable.rs).

  portable_exe.py make <dbine.exe> <out.exe>
      Copies the exe the release just built, once it's sure no installer
      marked it. Tauri's bundler writes the installer's type into the exe
      while it packs each installer and puts the unmarked, unsigned exe back
      afterwards; the app reads that mark to tell how it was installed, and
      only an unmarked one updates itself as the portable exe. Sign the copy
      afterwards (scripts/win-sign.py, then `tauri signer sign`).

  portable_exe.py manifest <latest.json> <exe> <version> --repo <owner/name> [--conf <tauri.conf.json>]
      Checks the exe's updater signature (`<exe>.sig`: the conf's key, bound
      to <version>) and adds the `windows-x86_64-portable` entry to
      latest.json, keeping every other platform. latest.json is rewritten
      only when everything checked out.

Only the standard library; the signature check is make-latest-json.py's.
Tests: python3 scripts/test_portable_exe.py
"""

import argparse
import importlib.util
import json
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("make_latest_json", HERE / "make-latest-json.py")
mlj = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mlj)

ASSET = "DBine_x64-portable.exe"
PLATFORM = "windows-x86_64-portable"
# tauri-utils' `__TAURI_BUNDLE_TYPE` before the bundler patches it. The
# values it's compared with (`…_NSS`, `…_MSI`…) are in the exe too, so only
# this one says whether it's marked.
UNMARKED = b"__TAURI_BUNDLE_TYPE_VAR_UNK"


def check_unpatched(data):
    """Raise `Fail` unless the exe carries the unmarked bundle type once."""
    count = data.count(UNMARKED)
    if count != 1:
        raise mlj.Fail(
            f"the exe has the unmarked bundle type {count} times, not once: an installer's "
            "type was left in it (or Tauri changed how it marks exes); it would update as "
            "that installer, not as the portable exe"
        )


def add_portable(manifest, version, sig_text, url):
    """`manifest` with the portable entry added. Raise `Fail` when the
    manifest or the signature belongs to another version."""
    listed = str(manifest.get("version", "")).removeprefix("v")
    if listed != version:
        raise mlj.Fail(f"latest.json is for version {listed or '(none)'}, not {version}")
    sig_text = sig_text.strip()
    signed = mlj.signed_version(mlj.parse_signature(sig_text)["trusted"])
    if signed != version:
        raise mlj.Fail(f"{ASSET}: signed for version {signed or '(none)'}, not {version}")
    platforms = dict(manifest.get("platforms") or {})
    platforms[PLATFORM] = {"signature": sig_text, "url": url}
    return {**manifest, "platforms": platforms}


def asset_url(repo, version):
    return f"https://github.com/{repo}/releases/download/v{version}/{ASSET}"


def make(exe, out):
    data = pathlib.Path(exe).read_bytes()
    check_unpatched(data)
    pathlib.Path(out).write_bytes(data)


def manifest(latest, exe, version, repo, conf):
    exe = pathlib.Path(exe)
    sig_text = pathlib.Path(f"{exe}.sig").read_text(encoding="utf-8")
    key_id, public = mlj.parse_pubkey(mlj.read_pubkey(conf))
    mlj.verify_artifact(exe, sig_text, key_id, public, version)
    path = pathlib.Path(latest)
    doc = json.loads(path.read_text(encoding="utf-8"))
    doc = add_portable(doc, version, sig_text, asset_url(repo, version))
    path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    m = sub.add_parser("make")
    m.add_argument("exe")
    m.add_argument("out")
    f = sub.add_parser("manifest")
    f.add_argument("latest")
    f.add_argument("exe")
    f.add_argument("version")
    f.add_argument("--repo", required=True)
    f.add_argument("--conf", default=str(mlj.DEFAULT_CONF))
    args = parser.parse_args(argv)
    try:
        if args.command == "make":
            make(args.exe, args.out)
        else:
            manifest(args.latest, args.exe, args.version, args.repo, args.conf)
    except (mlj.Fail, OSError, ValueError) as e:
        print(f"::error::{e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
