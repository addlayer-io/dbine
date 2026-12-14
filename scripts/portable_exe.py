#!/usr/bin/env python3
"""The portable Windows exe of a release, `DBine_x64-portable.exe`
(docs/distribution.md): the release's own `dbine.exe`, shipped without an
installer. It updates itself from the `windows-x86_64-portable-zst` entry of
latest.json: the same exe compressed with zstd (`DBine_x64-portable.exe.zst`,
about 0.29 of its size), signed as it is published, which the app verifies
and then inflates (src-tauri/src/portable.rs). The raw exe stays published
for first downloads, with its own `windows-x86_64-portable` entry.

  portable_exe.py make <dbine.exe> <out.exe>
      Copies the exe the release just built, once it's sure no installer
      marked it. Tauri's bundler writes the installer's type into the exe
      while it packs each installer and puts the unmarked, unsigned exe back
      afterwards; the app reads that mark to tell how it was installed, and
      only an unmarked one updates itself as the portable exe. Sign the copy
      afterwards (scripts/win-sign.py, then `tauri signer sign`).

  portable_exe.py pack <exe> <out.zst>
      The self-update payload: the signed exe compressed with the zstd CLI
      (level 19, with the frame checksum), checked to inflate back to
      exactly the exe. Sign it afterwards (`tauri signer sign`): the app
      verifies the signature of these compressed bytes before inflating.

  portable_exe.py manifest <latest.json> <exe> <version> --repo <owner/name> [--conf <tauri.conf.json>]
      Checks the updater signatures of the exe and of `<exe>.zst` (each
      `.sig`: the conf's key, bound to <version>) and that the payload
      inflates to exactly the exe, then adds the `windows-x86_64-portable`
      (raw exe) and `windows-x86_64-portable-zst` (payload) entries to
      latest.json, keeping every other platform. latest.json is rewritten
      only when everything checked out.

Only the standard library and the zstd CLI; the signature check is
make-latest-json.py's.
Tests: python3 scripts/test_portable_exe.py
"""

import argparse
import hashlib
import importlib.util
import json
import pathlib
import shutil
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("make_latest_json", HERE / "make-latest-json.py")
mlj = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mlj)

ASSET = "DBine_x64-portable.exe"
PLATFORM = "windows-x86_64-portable"
# The self-update payload and its entry (src-tauri/src/commands/updates.rs).
PAYLOAD_ASSET = f"{ASSET}.zst"
PAYLOAD_PLATFORM = "windows-x86_64-portable-zst"
ZSTD_LEVEL = 19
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


def add_portable(manifest, version, entries):
    """`manifest` with the portable entries added: `entries` maps each
    platform key to (signature text, url). Raise `Fail` when the manifest
    or a signature belongs to another version."""
    listed = str(manifest.get("version", "")).removeprefix("v")
    if listed != version:
        raise mlj.Fail(f"latest.json is for version {listed or '(none)'}, not {version}")
    platforms = dict(manifest.get("platforms") or {})
    for platform, (sig_text, url) in entries.items():
        sig_text = sig_text.strip()
        signed = mlj.signed_version(mlj.parse_signature(sig_text)["trusted"])
        if signed != version:
            raise mlj.Fail(f"{platform}: signed for version {signed or '(none)'}, not {version}")
        platforms[platform] = {"signature": sig_text, "url": url}
    return {**manifest, "platforms": platforms}


def asset_url(repo, version, asset=ASSET):
    return f"https://github.com/{repo}/releases/download/v{version}/{asset}"


def make(exe, out):
    data = pathlib.Path(exe).read_bytes()
    check_unpatched(data)
    pathlib.Path(out).write_bytes(data)


def zstd_cli():
    found = shutil.which("zstd")
    if not found:
        raise mlj.Fail("the zstd command isn't installed: the portable exe's payload can't be made or checked")
    return found


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def inflated_sha256(payload):
    """SHA-256 of what the zstd `payload` inflates to, streamed through
    `zstd -dc` (which checks the frame's checksum). Raise `Fail` when it
    doesn't inflate."""
    h = hashlib.sha256()
    with subprocess.Popen([zstd_cli(), "-d", "-c", "-q", str(payload)], stdout=subprocess.PIPE) as proc:
        for chunk in iter(lambda: proc.stdout.read(1 << 20), b""):
            h.update(chunk)
    if proc.returncode != 0:
        raise mlj.Fail(f"{pathlib.Path(payload).name}: zstd can't inflate it (exit {proc.returncode})")
    return h.hexdigest()


def check_payload(exe, payload):
    """Raise `Fail` unless `payload` is a zstd frame that inflates to
    exactly `exe`."""
    with open(payload, "rb") as f:
        if f.read(4) != b"\x28\xb5\x2f\xfd":
            raise mlj.Fail(f"{pathlib.Path(payload).name}: not a zstd frame")
    if inflated_sha256(payload) != sha256_file(exe):
        raise mlj.Fail(f"{pathlib.Path(payload).name}: doesn't inflate to {pathlib.Path(exe).name}")


def pack(exe, out):
    """The self-update payload: `exe` compressed with zstd, checked."""
    exe, out = pathlib.Path(exe), pathlib.Path(out)
    subprocess.run(
        [zstd_cli(), f"-{ZSTD_LEVEL}", "-T0", "--check", "-q", "-f", str(exe), "-o", str(out)],
        check=True,
    )
    try:
        check_payload(exe, out)
    except mlj.Fail:
        out.unlink(missing_ok=True)
        raise
    print(f"{out.name}: {out.stat().st_size} bytes ({exe.stat().st_size} raw)")


def manifest(latest, exe, version, repo, conf):
    exe = pathlib.Path(exe)
    payload = exe.with_name(exe.name + ".zst")
    key_id, public = mlj.parse_pubkey(mlj.read_pubkey(conf))
    entries = {}
    for platform, path, asset in [(PLATFORM, exe, ASSET), (PAYLOAD_PLATFORM, payload, PAYLOAD_ASSET)]:
        sig_text = pathlib.Path(f"{path}.sig").read_text(encoding="utf-8")
        mlj.verify_artifact(path, sig_text, key_id, public, version)
        entries[platform] = (sig_text, asset_url(repo, version, asset))
    check_payload(exe, payload)
    path = pathlib.Path(latest)
    doc = json.loads(path.read_text(encoding="utf-8"))
    doc = add_portable(doc, version, entries)
    path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    m = sub.add_parser("make")
    m.add_argument("exe")
    m.add_argument("out")
    k = sub.add_parser("pack")
    k.add_argument("exe")
    k.add_argument("out")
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
        elif args.command == "pack":
            pack(args.exe, args.out)
        else:
            manifest(args.latest, args.exe, args.version, args.repo, args.conf)
    except (mlj.Fail, OSError, ValueError, subprocess.CalledProcessError) as e:
        print(f"::error::{e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
