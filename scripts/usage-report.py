#!/usr/bin/env python3
"""How many DBine installations are used each day, from AddLayer's own counter.

Reads `GET https://telemetry.dbine.com/api/v1/stats` (the Worker in the
corporate repository's `telemetry/`), which answers the totals per day: the
installations that opened DBine (one random id per installation and day), how
many of them were first launches, and the split by version, operating system,
language and country.

The key is in the macOS keychain (service `dbine-telemetry-stats-key`) or in
the `DBINE_STATS_KEY` environment variable. It is never printed.

    python3 scripts/usage-report.py            # the last 30 days
    python3 scripts/usage-report.py 90         # the last 90 days
"""

import datetime as dt
import json
import os
import subprocess
import sys
import urllib.request

URL = "https://telemetry.dbine.com/api/v1/stats"


def key() -> str:
    env = os.environ.get("DBINE_STATS_KEY")
    if env:
        return env.strip()
    out = subprocess.run(
        ["security", "find-generic-password", "-s", "dbine-telemetry-stats-key", "-w"],
        capture_output=True, text=True,
    )
    if out.returncode != 0 or not out.stdout.strip():
        sys.exit("No key: set DBINE_STATS_KEY or save it in the keychain (dbine-telemetry-stats-key).")
    return out.stdout.strip()


def fetch(days: int, today: dt.date) -> dict:
    query = f"?from={today - dt.timedelta(days=days - 1)}&to={today}"
    req = urllib.request.Request(URL + query, headers={"Authorization": f"Bearer {key()}", "User-Agent": "dbine-usage-report"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.load(r)


def top(rows: list, limit: int = 8) -> list:
    """The breakdown rows (`day`, `name`, `n`) added up over the days: [(name, installation-days)], biggest first."""
    total: dict = {}
    for r in rows:
        total[r["name"]] = total.get(r["name"], 0) + r["n"]
    return sorted(total.items(), key=lambda kv: (-kv[1], kv[0]))[:limit]


def summarize(stats: dict) -> str:
    days = stats.get("days", [])
    out = ["day         active  new"]
    for d in days:
        out.append(f"{d['day']}  {d['active']:6d}  {d['new'] or 0:3d}")
    if days:
        avg = sum(d["active"] for d in days) / len(days)
        out.append(f"\naverage: {avg:.1f} installations a day over {len(days)} days with use; best day {max(d['active'] for d in days)}")
    for title, name in (("version", "app"), ("os", "os"), ("language", "lang"), ("country", "country")):
        rows = top(stats.get(name, []))
        if rows:
            out.append(f"\nby {title} (installation-days): " + ", ".join(f"{k or '?'} {v}" for k, v in rows))
    return "\n".join(out)


def main(days: int) -> None:
    print(summarize(fetch(days, dt.datetime.now(dt.timezone.utc).date())))


if __name__ == "__main__":
    if len(sys.argv) > 2 or (len(sys.argv) == 2 and not sys.argv[1].isdigit()):
        sys.exit(__doc__)
    main(int(sys.argv[1]) if len(sys.argv) == 2 else 30)
