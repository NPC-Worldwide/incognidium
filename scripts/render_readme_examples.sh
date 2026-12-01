#!/bin/bash
# Render all sites listed in sites.txt into a dated archive and copy successes to
# the stable README paths. The manifest includes the engine version stamp.
#
# Usage:
#   bash scripts/render_readme_examples.sh [limit]
# Examples:
#   bash scripts/render_readme_examples.sh       # all sites
#   bash scripts/render_readme_examples.sh 10    # first 10 sites

set -e
cd "$(dirname "$0")/.."

LIMIT_ARG="${1:-}"

if [ -n "$LIMIT_ARG" ]; then
    python3 scripts/render_readme_examples.py --limit "$LIMIT_ARG"
else
    python3 scripts/render_readme_examples.py
fi
