# Incognidium v0.1.12

The headline of this release: **the engine now clears anti-bot interstitials on its own.** Headless-Chrome is gone from the codebase entirely — no `chaser-cf`, no external browser, no CDP. Challenge pages are solved by running their own JavaScript in our built-in engine.

## Engine: no more external browser

- **Removed the `chaser-cf` / headless-Chrome dependency.** The entire "solve this challenge with a real Chrome" path is deleted, including the `challenge-solver` cargo feature, its `cfg` gates, and the silent no-op fallback that used to display the interstitial unsolved. The stealth-browser crate and `tokio` are no longer dependencies (db36fee, 0719aee).
- **Client-side challenges are solved in-engine.** When a page returns a JS-challenge interstitial, the engine parses it, runs its scripts (which compute the answer and call `form.requestSubmit()`), captures the resulting form submission, and replays it as an HTTP request — looping a few times for chained challenges (0719aee).
- **Rate-limit resilience.** The document fetch now backs off and retries on HTTP 429/503, honoring `Retry-After` instead of returning an empty body as if it were the page (50d23bd).

## Rendering: component-based pages

- **Window opens before the network.** The GUI now creates its window immediately with a loading placeholder and fetches the page on a background thread, instead of blocking on the fetch before any window appears (6113fda).
- **Block pages are detected.** Pages that serve an explicit "access denied / blocked" response after a challenge are recognised and handled rather than rendered as if they were content (6113fda).
- **Subresources no longer re-solve challenges.** External scripts and SVG sprites are fetched as plain requests using the cleared session cookies, instead of spawning the challenge solver per bundle (6113fda).
- **Dynamically-loaded bundles execute.** `execute_scripts_and_drain` re-collects a document's scripts after the first pass and runs newly added ones until stable — mirroring how a browser runs `<script>` tags inserted at runtime (50d23bd).
- **Lazy loaders are expanded.** Elements such as `<faceplate-loader src="concat:…">` are resolved into real script URLs (including the `concat:` chunk scheme) and executed, so a page's own component bundles bootstrap even when their loader is itself delivered from a bundle (50d23bd).
- **Module-loader crashes fixed.** A queueing stub for the async module loader (`SML.di`/`SML.dm`) prevents the `Cannot read properties of undefined (reading 'di')` errors that aborted every bundle before the real loader was instantiated (50d23bd).
- **Partial fragments fetch correctly.** Vendor partial endpoints now get their namespaced MIME type (`text/vnd.<domain>.partial+html`), so fragments return 200 instead of 406, and a wildcard retry covers the rest.
- **Higher external-script ceiling.** The cap on external scripts was raised from 20 to 128 so pages that legitimately ship 20+ bundles aren't truncated.

## Polish & correctness

- **Address-bar caret placement.** Clicking into the address bar now places the cursor at the click position on repeat focus instead of re-selecting the whole URL every time.
- **Repository cleanup.** Removed site-specific references throughout; the only remaining vendor name is the external `chaser_cf` API surface, which is now gone too.
- **CI green.** Formatting, clippy, and the full workspace test suite pass across Linux, macOS, and Windows.

## Compatibility

- The `challenge-solver` cargo feature is removed. Plain `cargo build`, CI, and release artifacts all include challenge solving — there is no flag to remember.
- `incognidium-net` no longer depends on `chaser-cf` or `tokio`.
