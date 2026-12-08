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

## Desktop (Tauri)

`crates/deck-desktop` (C10b) is a Windows-first desktop shell built with Tauri 2. It is a **pure shell**: a webview pointed at the Deck server URL — the same HTTP/WS surface a browser uses — plus a tray icon with an unread badge, a global hotkey, an NSIS installer, and signed internal auto-update scaffolding. It is a separate release unit from `deck-server` (no code sharing, no path dependency).

**What the shell does.**

- Loads `http://localhost:8080` by default (the committed config only ever carries the localhost default, per the public-repo rules). The real server address is a runtime value: the `DECK_SERVER_URL` env var or a `--url <value>` CLI argument (argument wins over env). The main window is created at startup in `src/main.rs` (not in `tauri.conf.json`) so the URL can be resolved at runtime — Tauri 2.13 has no API to re-point an existing webview. In dev it loads the Vite dev server; in release it loads the resolved URL (an unparseable override falls back to the localhost default instead of failing to start). File previews load over the server's normal `/files` HTTP endpoint; the Tauri asset protocol is enabled with an **empty scope** in `tauri.conf.json` (so no local file is ever served), which `tauri-build` requires whenever the `protocol-asset` Cargo feature is on — the scope can be widened later if the asset protocol is ever actually used.
- Tray icon: left-click toggles the window; the menu offers *Open Deck*, *Check for updates*, and *Quit*. Closing the window hides it (tray-resident); only *Quit* exits the process.
- Unread badge: the web bundle emits a `deck:unread` event with the total unread across channels whenever it changes (`web/src/desktop-bridge.ts`, hooked in `Shell.tsx`); the tray shows `{n} unread` — as the tray title on Windows, tooltip fallback elsewhere. At 0 it shows nothing.
- Global hotkey: `Ctrl+Shift+D` on Windows (`Cmd+Shift+D` on macOS) toggles show/hide+focus. Change it by editing `GLOBAL_HOTKEY` in `crates/deck-desktop/src/main.rs`.
- Auto-update: Tauri's signed updater (release flow below). Checking is manual (tray menu) or, with `DECK_DESKTOP_CHECK_UPDATES=1`, once at startup in the background — default off, because the internal feed may be down and startup must never block or fail on it. An update is installed only after you confirm in a dialog; there is no silent auto-install.

**Prerequisites (build machine).** Windows 10/11 with the Rust MSVC toolchain and the Windows SDK (Tauri's standard Windows setup). End users need nothing extra: the WebView2 runtime is preinstalled on Windows 10/11. NSIS itself is not required — the Tauri CLI downloads the bundling toolchains it needs for `tauri build`.

**Dev.** With a server running:

```
cd crates/deck-desktop
cargo tauri dev
```

This runs `npm --prefix ../web run dev` (Vite on port 5173, whose proxy already forwards `/auth`, `/channels`, `/ws`, … to the local server) and opens the shell against `http://localhost:5173`. Pointing the shell at a non-localhost server: set `DECK_SERVER_URL` (or pass `--url`) before launching.

**Release (signing + installer).** On the build machine:

1. Generate the updater signing keypair. The private key file lands in the crate directory and is gitignored — never commit it:

   ```
   cargo tauri signer generate -w deck-desktop.key
   ```

2. Paste the **public** key into `crates/deck-desktop/tauri.conf.json` → `plugins.updater.pubkey` (replacing the `CHANGE_ME` placeholder — until then `tauri build` fails and update checks report an invalid key, by design). Also set `plugins.updater.endpoint` to your internal update feed (the committed value is a neutral placeholder).
3. Build:

   ```
   cargo tauri build
   ```

   The NSIS installer lands in `target/release/bundle/nsis/` (per-user install, no one-click mode, no language selector — see `plugins.nsis`). Keep `version` in `tauri.conf.json` in sync with the server release the shell ships against, so the update feed's version comparison is meaningful.

**Update feed expectations.** The endpoint serves Tauri's standard `latest.json` (current `version`, optional notes/pub date, and per-platform artifact URL + signature). The feed is internal; `tauri build` signs the artifact with the key from step 1, and the app verifies that signature against the committed public key before offering to install — an artifact from any other key is rejected.

**Not in CI on purpose.** CI (the `desktop` job, windows-latest + MSVC) runs format/clippy/`cargo check`/unit tests for the desktop crate, but never `tauri build`: NSIS bundling and updater signing belong to the release machine, and the committed repo deliberately carries no signing material.

## Voice huddles (LiveKit)

Voice huddles (C11) are audio-only huddle rooms inside channels, backed by a self-hosted [LiveKit](https://livekit.io/) server. Deck does no WebRTC itself: audio flows directly between the browser and the LiveKit container. Deck's role is (1) telling the web app whether voice is configured (`GET /huddle/status`) and (2) minting a short-lived LiveKit access token (JWT, HS256, 1 h TTL) for a **member** of the channel (`POST /channels/{id}/huddle/token`) — the token is bound to that channel's room and grants publish/subscribe only (no admin, no room creation).

**One huddle per channel (Slack-style).** The room name is a pure function of the channel id (`huddle_` + channel id), so everyone in the channel lands in the same room and Deck stores no per-room state. The LiveKit server auto-creates the room on first join (no explicit CreateRoom call); its `empty_timeout` (~5 min) closes it again when everyone leaves.

**Enabling voice.** Voice is off by default; enabling it takes three steps:

1. Start the optional LiveKit container (defined under the `voice` profile in `compose.yaml`):

   ```
   docker compose --env-file deck.env up -d --build --profile voice
   ```

   On first boot with no keys configured, LiveKit **generates an API key and secret and prints them to the container logs** (`docker compose logs livekit`). (Alternatively: `docker run --rm livekit/livekit-server:latest generate-keys`.)

2. Put the values in `deck.env` (see `deck.env.example`) and restart deck:

   - `DECK_LIVEKIT_URL` — the LiveKit API address **the browsers reach** (`http://127.0.0.1:7880` locally). The server derives the `ws`/`wss` URL the browser connects with and serves it; only the key/secret never leave the server process.
   - `DECK_LIVEKIT_API_KEY` / `DECK_LIVEKIT_API_SECRET` — the printed pair (key: 10 alphanumeric, secret: 20+ alphanumeric). These sign the huddle tokens; a partially configured trio fails startup with a clear error.
   - To keep the same keys across LiveKit container restarts, set `LIVEKIT_KEYS: ${DECK_LIVEKIT_API_KEY}:${DECK_LIVEKIT_API_SECRET}` in the `livekit` service (see the comment block in `compose.yaml`). Without it, each restart generates a fresh pair and previously minted tokens stop verifying.

With nothing set the server logs `voice: disabled (LiveKit not configured)` at boot, the huddle endpoints return `503 {error:'voice disabled'}`, and the web app hides the mic button — same disabled-mode posture as Web Push.

**User side.** In a channel, the mic button in the top bar opens the huddle: the browser requests a join token, connects to LiveKit (WebSocket signaling + WebRTC media), and captures the microphone (`getUserMedia`) — a permission denial leaves you in the room listening-only with a retry banner. The participant list shows everyone in the room (name from the token, speaking ring, muted state), with your own mute toggle and a Leave button. The modal tears the connection down on close, channel switch, or unmount.

**Ports.** `7880/tcp` — API + browser WebSocket signaling; `7881-7882/udp` — WebRTC media (constrained from the default 50000-60000 range; see `compose.yaml`). Browsers need a **secure origin** (`https://` or `http://localhost`) to access the microphone; on plain `http://` huddles stay visible but the browser refuses capture (the listen-only state above).

**No TURN in v1 (by decision).** Media relies on WebRTC host candidates — i.e. participants on the same network/tailnet as the container. Participants joining from outside the tailnet would need a TURN server configured on the LiveKit side (`turn_servers:` / the TURN ports); that is a deployment concern for a later phase, not a code change.

**Not in v1 (documented future items).** Screen share (audio-only for now), and webhook-driven "huddle started" channel announcements (the room lifecycle is not currently mirrored into the channel history).

**What is exercised where.** The JWT path is verified **offline** in unit tests (a token is built and decoded against the crate's own verifier — claims, grants, TTL); the endpoints are covered by gated integration tests against the real binary (disabled 503s, member/non-member gating, room/URL/claims of a minted token) with fake credentials — no test ever contacts a LiveKit server. Actual audio (container, ports, mic) is exercised manually per the steps above; it is not part of CI.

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
