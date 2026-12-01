# Example Renders Archive

This directory holds the screenshot examples embedded in the top-level README.

- **Stable paths** (`assets/examples/{site}/{page}.png`) are the current renders
  shown by README.md.
- **Dated archives** (`assets/examples/YYYY-MM-DD/...`) keep previous render runs
  so progress can be compared over time.
- **`manifest.json`** records the engine version stamp and the result of the last
  run (which site rendered, where it is archived, and whether it succeeded).

## Regenerating

Make sure the release binary is built:

```bash
cargo build --release --bin render_to_png
```

Then run the helper:

```bash
# Single-threaded, all sites (safest, no CPU/memory overload)
python3 scripts/render_readme_examples.py

# Or use the shell wrapper
bash scripts/render_readme_examples.sh

# Render only the first 10 sites for a quick smoke test
python3 scripts/render_readme_examples.py --limit 10
```

Successful renders are copied to the stable README paths automatically. Set
`--no-copy-latest` to skip updating the stable paths.

## Version stamp

The manifest version is derived from `Cargo.toml`'s workspace version plus the
run date, for example `0.1.12-2026-11-29`. This makes it easy to see which
engine version produced each archive.
