#!/usr/bin/env python3
"""Render every site listed in sites.txt to PNG and stamp the output with the engine version.

Outputs are written to a dated archive directory so the README's Example Renders
can be tracked over time. The latest successful renders are also copied to the
stable README paths (assets/examples/{site_dir}/{page}.png), and a manifest is
written to assets/examples/manifest.json.

The script is intentionally single-threaded to avoid overloading the machine
while rendering real pages with subresource fetches and JS execution.

Usage:
    python3 scripts/render_readme_examples.py [--limit N] [--no-copy-latest]
"""

import argparse
import datetime
import json
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SITES_FILE = REPO / "sites.txt"
EXAMPLES_DIR = REPO / "assets" / "examples"
BLANK_PATH = REPO / "tmp" / "blank.html"


def parse_sites(path: Path, limit: int | None = None):
    sites = []
    with path.open(encoding="utf-8") as f:
        for line in f:
            line = line.split("#", 1)[0].strip()
            if not line:
                continue
            parts = [p.strip() for p in line.split("|")]
            if len(parts) >= 3:
                sites.append((parts[0], parts[1], parts[2]))
                if limit is not None and len(sites) >= limit:
                    break
    return sites


def name_to_paths(name: str, archive_dir: Path) -> tuple[Path, Path]:
    """Return (archive_png, stable_png) for a site name."""
    if name == "default":
        return archive_dir / "default.png", EXAMPLES_DIR / "default.png"
    if "_" in name:
        site_dir, page = name.split("_", 1)
    else:
        site_dir, page = name, "main"
    return (
        archive_dir / site_dir / f"{page}.png",
        EXAMPLES_DIR / site_dir / f"{page}.png",
    )


def discover_version() -> str:
    """Use Cargo.toml workspace version and today's date as the version stamp."""
    cargo_toml = REPO / "Cargo.toml"
    version = "0.0.0"
    if cargo_toml.exists():
        m = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml.read_text(), re.M)
        if m:
            version = m.group(1)
    date = datetime.date.today().isoformat()
    return f"{version}-{date}"


def discover_render_bin() -> Path:
    render_bin = REPO / "target" / "release" / "render_to_png"
    if not render_bin.exists():
        render_bin = REPO / "target" / "debug" / "render_to_png"
    if not render_bin.exists():
        raise RuntimeError(
            "render_to_png binary not found; build it first with:\n"
            "  cargo build --release --bin render_to_png"
        )
    return render_bin


def ensure_blank_html() -> str:
    BLANK_PATH.parent.mkdir(parents=True, exist_ok=True)
    if not BLANK_PATH.exists():
        BLANK_PATH.write_text(
            '<!doctype html><html><head><meta charset="utf-8"></head>'
            '<body style="background:white"></body></html>',
            encoding="utf-8",
        )
    return BLANK_PATH.as_uri()


def render_one(name: str, url: str, category: str, archive_png: Path, render_bin: Path):
    archive_png.parent.mkdir(parents=True, exist_ok=True)
    if url.startswith("about:"):
        url = ensure_blank_html()

    cmd = [
        str(render_bin),
        url,
        str(archive_png),
        "--viewport-width",
        "1024",
        "--max-height",
        "2000",
    ]
    start = time.monotonic()
    try:
        result = subprocess.run(
            cmd, cwd=REPO, capture_output=True, text=True, timeout=240
        )
    except subprocess.TimeoutExpired:
        return name, url, False, "timeout after 240s", "", 0.0
    except Exception as e:
        return name, url, False, str(e), "", 0.0

    elapsed = time.monotonic() - start
    ok = (
        result.returncode == 0
        and archive_png.exists()
        and archive_png.stat().st_size > 500
    )
    return name, url, ok, result.stderr, result.stdout, elapsed


def copy_to_stable(archive_png: Path, stable_png: Path):
    stable_png.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(archive_png, stable_png)


def main():
    parser = argparse.ArgumentParser(
        description="Render README example screenshots"
    )
    parser.add_argument(
        "--limit", type=int, default=None, help="only render first N sites"
    )
    parser.add_argument(
        "--no-copy-latest",
        action="store_true",
        help="do not copy successful renders to the stable README paths",
    )
    args = parser.parse_args()

    version = discover_version()
    date = version.split("-", 1)[1] if "-" in version else "unknown"
    archive_dir = EXAMPLES_DIR / date
    manifest_path = EXAMPLES_DIR / "manifest.json"

    render_bin = discover_render_bin()
    sites = parse_sites(SITES_FILE, limit=args.limit)
    if not sites:
        print(f"No sites parsed from {SITES_FILE}")
        return 1

    print(f"Rendering {len(sites)} sites with version stamp: {version}")
    print(f"Archive output: {archive_dir}")
    print("Render timeout: 240s per site")

    results = []
    for idx, (name, url, category) in enumerate(sites, start=1):
        archive_png, stable_png = name_to_paths(name, archive_dir)
        res = render_one(name, url, category, archive_png, render_bin)
        results.append(res)
        ok = res[2]
        if ok and not args.no_copy_latest:
            copy_to_stable(archive_png, stable_png)
        status = "OK" if ok else "FAIL"
        print(f"[{idx:>3}/{len(sites)}] {status} {name} ({res[5]:.1f}s)")
        if not ok and res[3]:
            for ln in res[3].strip().splitlines()[-3:]:
                print(f"         {ln}")

    ok_count = sum(1 for r in results if r[2])
    fail_count = len(results) - ok_count

    manifest = {
        "version": version,
        "date": date,
        "rendered_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "binary": str(render_bin),
        "sites": [
            {
                "name": r[0],
                "url": r[1],
                "ok": r[2],
                "elapsed_seconds": round(r[5], 2),
                "archive_png": str(name_to_paths(r[0], archive_dir)[0]),
                "stable_png": str(name_to_paths(r[0], archive_dir)[1]),
            }
            for r in results
        ],
    }
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")

    print(f"\nDone. {ok_count}/{len(results)} succeeded, {fail_count} failed.")
    print(f"Manifest: {manifest_path}")
    print(f"Archive:  {archive_dir}")
    return 0 if fail_count == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
