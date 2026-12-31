#!/usr/bin/env python3
"""Notarize a signed DMG and staple its ticket (release.yml, "DMG notarized").

The app inside is already notarized; this does the same for the DMG that
carries it, so checking the download itself also passes.

    APPLE_ID=… APPLE_PASSWORD=… APPLE_TEAM_ID=… notarize_dmg.py <file.dmg>

A DMG Apple rejects ends at once, with Apple's log. A failed upload or a
service that doesn't answer is tried again. Stapling rewrites the DMG, so run
it before anything that hashes or uploads the file.
"""

import json
import os
import subprocess
import sys
import time

TRIES = 3
WAIT = "30m"
PAUSE = 60  # seconds between tries


class Rejected(Exception):
    pass


def run(cmd):
    return subprocess.run(cmd, capture_output=True, text=True)


def credentials(env):
    names = {"--apple-id": "APPLE_ID", "--password": "APPLE_PASSWORD", "--team-id": "APPLE_TEAM_ID"}
    missing = [n for n in names.values() if not env.get(n)]
    if missing:
        raise SystemExit(f"::error::Missing for the notarization: {', '.join(missing)}")
    return [part for flag, name in names.items() for part in (flag, env[name])]


def reply(out):
    """notarytool's JSON answer, or {} when it didn't get to give one."""
    try:
        got = json.loads(out)
    except ValueError:
        return {}
    return got if isinstance(got, dict) else {}


def submit(dmg, creds, run=run, pause=time.sleep):
    """Send `dmg` and wait for Apple's answer. Returns the submission's id."""
    waiting = None  # a submission Apple hadn't answered yet: ask for that one
    for n in range(1, TRIES + 1):
        what = ["wait", waiting] if waiting else ["submit", dmg, "--wait"]
        r = run(["xcrun", "notarytool", *what, "--timeout", WAIT, "--output-format", "json", *creds])
        got = reply(r.stdout)
        status, waiting = got.get("status"), got.get("id") or waiting
        if status == "Accepted":
            return waiting
        if status in ("Invalid", "Rejected"):
            log = run(["xcrun", "notarytool", "log", waiting, *creds])
            raise Rejected(f"Apple answered {status}:\n{log.stdout or log.stderr}")
        print(f"Try {n} of {TRIES}: {status or 'no answer'} {got.get('message', '')} {r.stderr.strip()}", flush=True)
        if n < TRIES:
            pause(PAUSE)
    raise SystemExit("::error::Apple's notary service didn't accept the DMG in time")


def staple(dmg, run=run, pause=time.sleep):
    """Attach the ticket: it can take a moment to be served."""
    for n in range(6):
        if n:
            pause(20)
        r = run(["xcrun", "stapler", "staple", dmg])
        if r.returncode == 0 and run(["xcrun", "stapler", "validate", dmg]).returncode == 0:
            return
    raise SystemExit(f"::error::The ticket couldn't be stapled to the DMG: {r.stdout}{r.stderr}")


def check(dmg, run=run):
    """What macOS says of the downloaded DMG."""
    if run(["codesign", "--verify", "--strict", dmg]).returncode != 0:
        raise SystemExit("::error::The DMG's signature doesn't verify after stapling")
    r = run(["spctl", "-a", "-vv", "-t", "open", "--context", "context:primary-signature", dmg])
    said = r.stdout + r.stderr
    if r.returncode != 0 or "source=Notarized Developer ID" not in said:
        raise SystemExit(f"::error::Gatekeeper doesn't take the DMG as notarized: {said}")


def main(argv, env=os.environ, run=run, pause=time.sleep):
    if len(argv) != 1 or not os.path.isfile(argv[0]):
        raise SystemExit("usage: notarize_dmg.py <file.dmg>")
    dmg = argv[0]
    creds = credentials(env)
    try:
        sent = submit(dmg, creds, run, pause)
    except Rejected as e:
        raise SystemExit(f"::error::{e}")
    staple(dmg, run, pause)
    check(dmg, run)
    print(f"{os.path.basename(dmg)}: notarized ({sent}) and stapled")


if __name__ == "__main__":
    main(sys.argv[1:])
