# Deck

A single-company Slack replacement demonstration project, written in Rust.

Deck is an experimental internal chat and collaboration system designed for one company (roughly 100–1,000 people, with headroom to grow). It aims to cover the day-to-day features that matter inside a single organization—channels, DMs, threads, reactions, search, file sharing, and a usable interface—while remaining self-hosted and free of per-seat pricing.

**Key design points**
- Single-company model (not multi-tenant SaaS).
- Every user automatically belongs to the core company-wide channel/team and can also belong to any number of additional teams or channels.
- Attractive, modern UI rather than bare terminal-style text.
- Built primarily in Rust.
- Demonstration of agent-assisted development (local LLM + agent harness with a human in the design and feedback loop).

> **Important:** This is a demonstration / experimental project. See the [Disclaimer](DISCLAIMER.md).

## Status

C0 scaffold complete: repo layout, `deck init` first-run setup wizard, minimal `deck serve` binary with a `/healthz` endpoint, and CI + pre-commit scanning. Features land in later chunks (C1 and up).

## Quick start

1. Clone the repository.
2. Run the first-run setup wizard (interactive; writes the gitignored `deck.env` and generates a session secret):

   ```
   cargo run -- init
   ```

3. Start the server, either natively:

   ```
   cargo run -- serve
   ```

   or with Docker:

   ```
   docker compose --env-file deck.env up -d --build
   ```

4. Check it is up: open `http://127.0.0.1:8080/healthz` (or your configured host and port) — you should get a JSON response like `{"ok":true,"service":"deck","version":"0.1.0"}`.

`deck.env` is created locally and never committed; `deck.env.example` shows the placeholder values it contains (replace `CHANGE_ME` values with your own).

## PWA & push notifications

Deck ships as an installable Progressive Web App (PWA) with Web Push notifications over VAPID — self-hosted, direct delivery to the browser's push service, no third-party gateway (no FCM/APNs account required).

**Installing the app.** In Chrome or Edge: the install icon in the address bar (or menu → *Cast, save, and share* → *Install page as app…*). The app then runs standalone with its own window icon and offline shell.

**Configuring Web Push.** Push is off by default; enabling it takes two steps:

1. Generate a VAPID keypair (EC P-256). Prints the values to set; nothing is written to disk:

   ```
   cargo run -- vapid-gen
   ```

2. Put the values in `deck.env` (and restart):

   - `DECK_VAPID_PRIVATE_KEY` — the private key (base64url, no padding). The server signs with it; it never leaves the process (it is not logged, and the `/me/vapid-public-key` endpoint serves only the public half).
   - `DECK_VAPID_SUBJECT` — a `mailto:` contact URI identifying the push endpoint (required by the VAPID spec whenever a key is set). Use your own contact address.

   With the key unset the server logs `push: disabled (no VAPID key)` at boot and the push endpoints return `503 {error:'push disabled'}`; the web app shows "Push is disabled on the server" in Settings.

**User side.** In the app: *Settings → Push notifications → Enable* (one browser permission prompt). The subscription is stored **on the server** — the browser keeps no local copy, so reinstalling the app or switching machines never loses the binding. The app also re-subscribes idempotently on every boot, which converges when browsers rotate subscriptions silently.

**Requirements and v1 limitations.**

- Browsers only register service workers (and therefore enable push) on **secure origins**: `https://` or `http://localhost`. On plain `http://` the app still works, but Settings reports "Push unavailable here".
- The push payload carries a notification summary (title/body/deep-link); the deep link opens the right channel in the app.
- **No retry queue in v1:** if the push service returns 404/410 the subscription row is dropped (the browser will re-subscribe on next boot); 429/5xx are logged and the send is dropped. At 100–1,000 users a missed off-line push is acceptable (in-app notifications are never affected — push is only the out-of-band channel).
- The service worker caches only the app shell and hashed build assets; **API traffic is never served from cache**, so an offline session shows the shell with stale-data indicators, never stale message content from a cache.
- Manifest icons are hand-written SVG (`web/public/icons/icon.svg`): Chromium accepts SVG manifest icons; a raster fallback (PNG 192/512) can be generated later if another platform needs it.
- End-to-end delivery to a real push service is not exercised in CI (no push service in the test environment); the payload builder and error classifier are unit-tested, and the subscription lifecycle (upsert/rotate/delete, per-user isolation, disabled-mode 503s) is covered by gated integration tests.

## Rule for demonstration projects

Any project intended for a public repository must be fully self-contained and free of personal, local, or environment-specific information.

- The committed code, configuration files, examples, and documentation must **not** contain:
  - Passwords, API keys, tokens, or secrets of any kind
  - Personal information (names, emails, usernames tied to a real person, etc.)
  - Network addresses of any kind (LAN IPs, public IPs, Tailscale IPs, hostnames, etc.)
  - Local file paths, directory structures, or machine-specific paths
  - Any other data unique to a particular computer, network, or person

- All such information must be supplied at runtime or setup time and stored only on the machine that is actually running the software (via a local config file, environment variables, a setup wizard, or a database created on first run and never committed).

- The repository must include a clear setup mechanism so a new user can provide their own values without modifying the committed source.

This rule applies to every demonstration, proof-of-concept, or teaching project that will be made public.

## License

This project is licensed under the [Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International License](LICENSE.md) (CC BY-NC-SA 4.0).

## Disclaimer

See [DISCLAIMER.md](DISCLAIMER.md) for important information about use of this software.
