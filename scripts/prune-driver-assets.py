#!/usr/bin/env python3
"""Drop from the `drivers` release the hosts no supported app downloads.

A GitHub release holds at most 1000 assets, and every app or driver release
adds a host per changed driver and target. A host is kept while it is one of:

(a) the hosts named by the catalogs of the last <keep> app releases (tags
    `v*`, by version): what those apps download first. The names are rebuilt
    from each tag's sources the same way build-driver-hosts.py builds them:
    `dbine-driver-<pkg>-<version>+p<protocol>.e<epoch>-<target>.gz`;
(b) the newest host that isn't yanked of each driver, protocol and epoch, per
    target (the published index);
(c) what each of those app versions switches to on its own: the app's rule
    (driver_index.resolve) with that tag's version and catalog against the
    published index.

Every other `dbine-driver-*.gz` asset is deleted (yanked hosts outside (a)
too) and taken out of its target's index, which is signed again and uploaded
with its .sig (driver_index.update_published). A host that isn't in its index
and went up less than a day ago is left alone: a driver release that hasn't
published its index yet.

Hosts no index lists go first, then each index, then the hosts it dropped:
that order frees room before the indexes are rewritten, at the cap too.

Nothing is deleted if the hosts of the newest app release aren't all there
(the naming drifted from build-driver-hosts.py, or the listing failed) or a
target's index is missing.

  scripts/prune-driver-assets.py [--keep 5] [--dry-run]
  scripts/prune-driver-assets.py --make-room [--releasing vX.Y.Z [--ref <sha>]] [--need N]

--make-room runs before a publish uploads new hosts: it deletes only if the
release lacks room for them (N, or the hosts of the releasing app's catalog
that aren't there yet) plus the index rewrite, and then with that app version
in the window (it isn't published yet, so the fail-safe check is on the one
before it). It fails before the upload, not halfway through it, if pruning
can't free enough.

Needs the tags fetched (`git fetch --tags`), `gh` with write access and, to
sign the indexes, TAURI_SIGNING_PRIVATE_KEY (driver_index.py).
"""

import argparse
import datetime
import re
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import driver_index  # noqa: E402

RELEASE = driver_index.RELEASE
TARGETS = ["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"]
ASSET = re.compile(r"^dbine-driver-([a-z0-9_]+)-(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?\+p\d+\.e\d+)-(.+)\.gz$")
GRACE = datetime.timedelta(days=1)


def run(cmd, capture=True):
    return subprocess.run(cmd, check=True, text=True, capture_output=capture).stdout


def show(tag, path):
    return run(["git", "show", f"{tag}:{path}"])


def app_tags(keep):
    """The last `keep` app release tags, newest first."""
    tags = [t for t in run(["git", "tag", "--list", "v*"]).split() if re.fullmatch(r"v\d+\.\d+\.\d+", t)]
    tags.sort(key=lambda t: tuple(map(int, t[1:].split("."))), reverse=True)
    return tags[:keep]


def floors_of(tag):
    """pkg -> driver id that the app built from `tag` carries in its catalog."""
    protocol = re.search(r"pub const PROTOCOL: u32 = (\d+);", show(tag, "crates/dbine-plugin/src/proto.rs")).group(1)
    host_toml = show(tag, "crates/dbine-plugin-host/Cargo.toml")
    epoch = re.search(r"^drivers-epoch = (\d+)", host_toml, re.M).group(1)
    features = re.findall(r'^([a-z0-9_]+) = \["dbine-drivers/', host_toml, re.M)
    lib = show(tag, "crates/dbine-drivers/src/lib.rs")
    built_in = re.findall(r'"([a-z0-9_]+)"', re.search(r"BUILT_IN: &\[&str\] = &\[([^\]]*)\]", lib).group(1))
    versions = {}
    for path in run(["git", "ls-tree", "-r", "--name-only", tag, "crates/drivers"]).split():
        if path.count("/") == 3 and path.endswith("/Cargo.toml"):
            toml = show(tag, path)
            name = re.search(r'^name = "dbine-driver-([a-z0-9_]+)"', toml, re.M)
            version = re.search(r'^version = "([^"]+)"', toml, re.M)
            if name and version:
                versions[name.group(1)] = version.group(1)
    return {pkg: f"{versions[pkg]}+p{protocol}.e{epoch}" for pkg in features if pkg not in built_in and pkg in versions}


def file_name(pkg, driver_id, target):
    return f"dbine-driver-{pkg}-{driver_id}-{target}.gz"


def hosts_of(floors):
    """(a): the host files an app with these catalog `floors` downloads, for every target."""
    return {file_name(pkg, i, t) for pkg, i in floors.items() for t in TARGETS}


def keep_set(tags, indexes):
    """The asset names to keep. `tags`: [(app version, floors)], newest
    first; `indexes`: target -> published index."""
    keep = set()
    for _, floors in tags:
        keep |= hosts_of(floors)  # (a)
    for target, index in indexes.items():
        for pkg, entries in index["drivers"].items():
            lines = {driver_index.parse_id(i)[1:] for i in entries if driver_index.DRIVER_ID.match(i)}
            for p, e in lines:  # (b)
                top = driver_index.newest(entries, p, e)
                if top:
                    keep.add(entries[top]["file"])
            for app, floors in tags:  # (c)
                if pkg in floors:
                    chosen = driver_index.resolve(entries, floors[pkg], app)
                    if chosen in entries:
                        keep.add(entries[chosen]["file"])
    return keep


def to_drop(assets, keep, indexes, now):
    """The `dbine-driver-*.gz` assets to delete: not kept, and not a host that
    went up in the last day without being in its index yet."""
    listed = {e["file"] for index in indexes.values() for entries in index["drivers"].values() for e in entries.values()}
    drop = []
    for a in assets:
        m = ASSET.match(a["name"])
        if not m or a["name"] in keep:
            continue
        created = a.get("created_at")
        if a["name"] not in listed and created:
            if now - datetime.datetime.fromisoformat(created.replace("Z", "+00:00")) < GRACE:
                continue
        drop.append(a)
    return drop


def check_safe(newest_tag, newest_hosts, names, indexes):
    """Why nothing may be deleted, or None."""
    missing = sorted(newest_hosts - names)
    if not newest_hosts or missing:
        return f"{newest_tag}: faltan {len(missing)} de {len(newest_hosts)} archivos esperados en el release (p. ej. {missing[:3]}); no se borra nada"
    absent = [t for t in TARGETS if t not in indexes]
    if absent:
        return f"falta el índice de {', '.join(absent)}; no se borra nada"
    return None


def window(keep, releasing=None, ref=None):
    """[(tag, version, floors)] of the app versions whose hosts stay, newest
    first: the last `keep` app tags, or, with `releasing` (the tag an app
    release is publishing, built from `ref`), that one and the `keep` - 1
    before it. Its tag may not exist yet (a promotion tags after the drivers)."""
    published = [t for t in app_tags(keep + 1) if t != releasing]
    out = [(t, t[1:], floors_of(t)) for t in published]
    if releasing:
        out.insert(0, (releasing, releasing[1:], floors_of(ref or releasing)))
    return out[:keep]


def read_indexes(tmp):
    indexes = {}
    for target in TARGETS:
        try:
            index = driver_index.download(target, Path(tmp) / "read")
        except (subprocess.CalledProcessError, ValueError, driver_index.Fail) as e:
            sys.exit(f"no pude leer index-{target}.json ({e}); no se borra nada")
        if index is not None:
            indexes[target] = index
    return indexes


def split_drop(drop, indexes):
    """(hosts no index lists, hosts some index lists): the first can go at
    once; the second only after their index drops them."""
    listed = {e["file"] for index in indexes.values() for entries in index["drivers"].values() for e in entries.values()}
    return [a for a in drop if a["name"] not in listed], [a for a in drop if a["name"] in listed]


def apply(repo, drop, indexes, tmp, settle):
    delete = lambda a: run(["gh", "api", "-X", "DELETE", f"repos/{repo}/releases/assets/{a['id']}"])
    unlisted, listed = split_drop(drop, indexes)
    # Hosts no index names go first: that frees room for rewriting the
    # indexes when the release is full (driver_index.INDEX_SLOTS).
    for a in unlisted:
        delete(a)
    # Then each index, before its hosts: an app that reads it never picks a
    # host about to go.
    gone = {}
    for a in listed:
        gone.setdefault(ASSET.match(a["name"]).group(3), set()).add(a["name"])
    for target, files in sorted(gone.items()):
        if target in indexes:
            driver_index.update_published(target, lambda index, f=files: driver_index.drop(index, f), Path(tmp) / target, settle=settle, must_exist=True)
    for a in listed:
        delete(a)


def room_needed(need, releasing_floors, names):
    """Free slots a publish needs: its new hosts (`need`, or those of the
    releasing app's catalog not in the release yet) plus the index rewrite."""
    if need is None:
        need = len(hosts_of(releasing_floors) - names) if releasing_floors is not None else 0
    return need + driver_index.INDEX_SLOTS


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--keep", type=int, default=5)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--settle", type=int, default=45, help="segundos antes de releer cada índice subido")
    ap.add_argument("--make-room", action="store_true", help="antes de publicar: borrar solo si no hay lugar para los hosts nuevos")
    ap.add_argument("--releasing", help="el tag de la versión de la app que se publica (con --make-room)")
    ap.add_argument("--ref", help="el commit que se publica, si el tag todavía no existe")
    ap.add_argument("--need", type=int, help="cuántos hosts nuevos se suben (sin esto, los del catálogo de --releasing que faltan)")
    args = ap.parse_args()
    if args.releasing and not re.fullmatch(r"v\d+\.\d+\.\d+", args.releasing):
        sys.exit(f"--releasing {args.releasing}: no es un tag de la app (vX.Y.Z)")

    tags = window(args.keep, args.releasing, args.ref)
    if not tags:
        sys.exit("no hay tags de la app (git fetch --tags)")

    repo, by_name = driver_index.release_assets()
    assets = list(by_name.values())
    names = set(by_name)
    releasing_floors = tags[0][2] if args.releasing else None
    if args.make_room:
        need = room_needed(args.need, releasing_floors, names)
        free = driver_index.CAP - len(assets)
        print(f"{len(assets)} archivos en el release; hacen falta {need} lugares y hay {free}")
        if free >= need:
            return

    with tempfile.TemporaryDirectory() as tmp:
        indexes = read_indexes(tmp)

        # Fail safe: the names rebuilt for the newest published release must
        # all be there, and every target's index. A release being published
        # hasn't uploaded its hosts yet: the check is on the one before it.
        published = [t for t in tags if t[0] != args.releasing]
        if not published:
            sys.exit("no hay una versión publicada de la app en la ventana; no se borra nada")
        reason = check_safe(published[0][0], hosts_of(published[0][2]), names, indexes)
        if reason:
            sys.exit(reason)

        keep = keep_set([(v, floors) for _, v, floors in tags], indexes)
        now = datetime.datetime.now(datetime.timezone.utc)
        drop = to_drop(assets, keep, indexes, now)
        print(f"versiones que se conservan: {', '.join(t for t, _, _ in tags)} ({len(keep)} archivos entre catálogos, más nuevos y a los que pasan solas)")
        print(f"{len(assets)} archivos en el release; se borran {len(drop)}")
        for a in drop:
            print("  -", a["name"])
        if args.make_room and driver_index.CAP - len(assets) + len(drop) < need:
            sys.exit(f"aun borrando {len(drop)} no alcanza: hacen falta {need} lugares. Bajá --keep a mano o sacá hosts que ya nadie use.")
        if args.dry_run or not drop:
            return
        apply(repo, drop, indexes, tmp, args.settle)


if __name__ == "__main__":
    try:
        main()
    except driver_index.Fail as e:
        sys.exit(f"error: {e}")
