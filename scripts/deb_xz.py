#!/usr/bin/env python3
"""The release's .deb with its archives compressed by xz (level 9) instead
of gzip (level 6): 58.6 MB -> 40.0 MB for 1.9.0 (docs/distribution.md).

Tauri's bundler takes the deb's compression from `bundle.linux.deb.compression`
only from tauri-utils 2.11, and the app's own build (tauri-build, which
parses the same tauri.conf.json and refuses a key it doesn't know) is on an
older one; the rpm's key has been there since 2.1 and is set in
tauri.conf.json. Until then the release rewrites the deb here, after the
bundler: the tar archives inside are kept byte for byte, only their
compression changes, so dpkg installs exactly the same files.

  deb_xz.py recompress <file.deb>
      Rewrites the deb in place: control.tar.gz and data.tar.gz become
      control.tar.xz and data.tar.xz (the ar members keep their order,
      dates, owners and modes), and each new archive is checked to
      decompress to the same tar as before. An archive that is already xz
      is kept. Sign the deb again afterwards (`tauri signer sign`): the
      bundler's .sig was for the gzip one.

  deb_xz.py manifest <latest.json> <file.deb> <version> [--conf <tauri.conf.json>]
      Checks the deb's updater signature (`<deb>.sig`: the conf's key,
      bound to <version>) and puts it in latest.json's `linux-x86_64-deb`
      entry, which the bundler wrote with the gzip deb's signature. The
      entry must already point at this deb. latest.json is rewritten only
      when everything checked out.

Only the standard library. Tests: python3 scripts/test_deb_xz.py
"""

import argparse
import gzip
import hashlib
import importlib.util
import json
import lzma
import os
import pathlib
import shutil
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("make_latest_json", HERE / "make-latest-json.py")
mlj = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mlj)

AR_MAGIC = b"!<arch>\n"
CHUNK = 1 << 20
XZ_PRESET = 9
PLATFORM = "linux-x86_64-deb"


class Member:
    """One ar member: its 60-byte header's fields and where its data is."""

    def __init__(self, header, offset):
        if header[58:60] != b"`\n":
            raise mlj.Fail("the .deb has a malformed ar header")
        self.name = header[:16].decode("ascii").strip().rstrip("/")
        self.mtime = header[16:28]
        self.uid = header[28:34]
        self.gid = header[34:40]
        self.mode = header[40:48]
        self.size = int(header[48:58].decode("ascii").strip())
        self.offset = offset

    def header(self, name, size):
        """This member's header with another name and size."""
        out = name.encode("ascii").ljust(16) + self.mtime + self.uid + self.gid + self.mode
        out += str(size).encode("ascii").ljust(10) + b"`\n"
        assert len(out) == 60
        return out


def members(f):
    """The ar members of the open deb `f`, in order."""
    f.seek(0)
    if f.read(8) != AR_MAGIC:
        raise mlj.Fail("not a .deb (no ar header)")
    out = []
    while True:
        header = f.read(60)
        if not header:
            return out
        if len(header) < 60:
            raise mlj.Fail("the .deb is truncated")
        m = Member(header, f.tell())
        out.append(m)
        f.seek(m.size + (m.size & 1), os.SEEK_CUR)


def check_layout(found):
    names = [m.name for m in found]
    if (
        len(names) != 3
        or names[0] != "debian-binary"
        or not names[1].startswith("control.tar")
        or not names[2].startswith("data.tar")
    ):
        raise mlj.Fail(f"unexpected .deb members {names}: expected debian-binary, control.tar.*, data.tar.*")


def section(f, m):
    """A reader of member `m`'s data only."""
    f.seek(m.offset)
    remaining = m.size

    class Section:
        def read(self, n=-1):
            nonlocal remaining
            if n is None or n < 0 or n > remaining:
                n = remaining
            data = f.read(n)
            remaining -= len(data)
            return data

    return Section()


def gzip_to_xz(f, m, out):
    """Writes member `m` (a gzip tar) to `out` as xz; returns the SHA-256 of
    the tar and the number of bytes written."""
    tar_hash = hashlib.sha256()
    comp = lzma.LZMACompressor(format=lzma.FORMAT_XZ, check=lzma.CHECK_CRC64, preset=XZ_PRESET)
    written = 0
    with gzip.GzipFile(fileobj=section(f, m), mode="rb") as tar:
        for chunk in iter(lambda: tar.read(CHUNK), b""):
            tar_hash.update(chunk)
            data = comp.compress(chunk)
            out.write(data)
            written += len(data)
    data = comp.flush()
    out.write(data)
    written += len(data)
    return tar_hash.hexdigest(), written


def xz_sha256(f, offset, size):
    """SHA-256 of what the xz stream at `offset` (`size` bytes) decompresses to."""
    f.seek(offset)
    h = hashlib.sha256()
    dec = lzma.LZMADecompressor(format=lzma.FORMAT_XZ)
    left = size
    while left:
        chunk = f.read(min(CHUNK, left))
        if not chunk:
            raise mlj.Fail("the new .deb is truncated")
        left -= len(chunk)
        h.update(dec.decompress(chunk))
    if not dec.eof:
        raise mlj.Fail("an xz archive in the new .deb is incomplete")
    return h.hexdigest()


def recompress(path):
    """Rewrites the deb at `path` with xz archives; returns (before, after) sizes."""
    path = pathlib.Path(path)
    before = path.stat().st_size
    with open(path, "rb") as src:
        found = members(src)
        check_layout(found)
        fd, tmp_name = tempfile.mkstemp(prefix=".deb-xz-", dir=path.parent)
        tmp = pathlib.Path(tmp_name)
        try:
            expected = {}
            with os.fdopen(fd, "w+b") as out:
                out.write(AR_MAGIC)
                for m in found:
                    if m.name.endswith(".tar.gz"):
                        name = m.name[: -len(".gz")] + ".xz"
                        header_at = out.tell()
                        out.write(b"\0" * 60)
                        digest, size = gzip_to_xz(src, m, out)
                        end = out.tell()
                        out.seek(header_at)
                        out.write(m.header(name, size))
                        out.seek(end)
                        expected[name] = digest
                    elif m.name == "debian-binary" or m.name.endswith(".tar.xz"):
                        out.write(m.header(m.name, m.size))
                        shutil.copyfileobj(section(src, m), out)
                        size = m.size
                    else:
                        raise mlj.Fail(f"{m.name}: neither gzip nor xz, left as it is would be odd")
                    if size & 1:
                        out.write(b"\n")
                # The new archives decompress to the very tars the bundler made.
                written = members(out)
                check_layout(written)
                for m in written:
                    if m.name in expected and xz_sha256(out, m.offset, m.size) != expected[m.name]:
                        raise mlj.Fail(f"{m.name}: doesn't decompress to the original archive")
            os.chmod(tmp, path.stat().st_mode & 0o7777)
            os.replace(tmp, path)
        except BaseException:
            tmp.unlink(missing_ok=True)
            raise
    return before, path.stat().st_size


def refresh_entry(manifest, version, sig_text, deb_name):
    """`manifest` with the deb entry's signature replaced. Raise `Fail` when
    the manifest is for another version or its entry isn't this deb."""
    listed = str(manifest.get("version", "")).removeprefix("v")
    if listed != version:
        raise mlj.Fail(f"latest.json is for version {listed or '(none)'}, not {version}")
    platforms = dict(manifest.get("platforms") or {})
    entry = platforms.get(PLATFORM)
    if not entry or not str(entry.get("url", "")).endswith(f"/{deb_name}"):
        raise mlj.Fail(f"latest.json has no {PLATFORM} entry for {deb_name}")
    platforms[PLATFORM] = {**entry, "signature": sig_text.strip()}
    return {**manifest, "platforms": platforms}


def manifest(latest, deb, version, conf):
    deb = pathlib.Path(deb)
    sig_text = pathlib.Path(f"{deb}.sig").read_text(encoding="utf-8")
    key_id, public = mlj.parse_pubkey(mlj.read_pubkey(conf))
    mlj.verify_artifact(deb, sig_text, key_id, public, version)
    path = pathlib.Path(latest)
    doc = json.loads(path.read_text(encoding="utf-8"))
    doc = refresh_entry(doc, version, sig_text, deb.name)
    path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    r = sub.add_parser("recompress")
    r.add_argument("deb")
    m = sub.add_parser("manifest")
    m.add_argument("latest")
    m.add_argument("deb")
    m.add_argument("version")
    m.add_argument("--conf", default=str(mlj.DEFAULT_CONF))
    args = parser.parse_args(argv)
    try:
        if args.command == "recompress":
            before, after = recompress(args.deb)
            print(f"{pathlib.Path(args.deb).name}: {before} -> {after} bytes")
        else:
            manifest(args.latest, args.deb, args.version, args.conf)
    except (mlj.Fail, OSError, ValueError, EOFError, lzma.LZMAError) as e:
        print(f"::error::{e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
