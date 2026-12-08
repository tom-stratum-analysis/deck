/* Deck service worker (C10a) — vanilla JS, no bundler, served at /sw.js.
 *
 * Two jobs:
 *  1. The offline shell: navigation requests go network-first and fall
 *     back to the cached app shell; hashed /assets/* go cache-first
 *     (immutable — the content hash changes when the file does, so a
 *     cached copy never goes stale for that name); everything else is
 *     network-first (API data is NEVER served from cache — it must be
 *     live).
 *  2. Web Push: the `push` event arrives with the decrypted payload the
 *     server signed with VAPID (AES-128-GCM, decrypted by the browser
 *     before delivery), and we show an OS notification. `notificationclick`
 *     focuses or opens the deep link.
 *
 * NOTE: this is the OUT-OF-BAND channel. The WebSocket client
 * (machine.ts / client.ts) is deliberately untouched — push never replaces
 * the live socket; it only reaches devices where no socket is open.
 */

const CACHE = "deck-shell-v1";
// The shell: the app entry (served for "/" and any unknown route via the
// SPA fallback) plus the small assets the offline screen needs.
const SHELL = ["/", "/manifest.webmanifest", "/icons/icon.svg"];

/* Update strategy (documented): we do NOT call self.skipWaiting(). A new
 * worker is installed in the background and only takes over when the user
 * next loads the app — no mid-session swap, which is the least-surprising
 * behavior for a chat app. We DO call clients.claim() on activate so tabs
 * opened after install are controlled immediately (no "worker shows up on
 * second load" gap). */
self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) => cache.addAll(SHELL))
      .catch((err) => console.debug("deck sw install:", err)),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((key) => key !== CACHE)
            .map((key) => caches.delete(key)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;

  // 1. Navigation: network-first, fall back to the cached shell. The
  //    cached "/" is the SPA entry — the router handles the real route.
  if (req.mode === "navigate") {
    event.respondWith(
      fetch(req)
        .then((res) => {
          const copy = res.clone();
          caches.open(CACHE).then((cache) => cache.put("/", copy));
          return res;
        })
        .catch(() =>
          caches
            .match("/")
            .then((hit) => hit || Response.error()),
        ),
    );
    return;
  }

  // 2. Hashed build assets: immutable — cache-first, backfilled from the
  //    network on a miss (first visit while offline skips the asset).
  if (url.pathname.startsWith("/assets/")) {
    event.respondWith(
      caches.match(req).then(
        (hit) =>
          hit ||
          fetch(req).then((res) => {
            const copy = res.clone();
            caches.open(CACHE).then((cache) => cache.put(req, copy));
            return res;
          }),
      ),
    );
    return;
  }

  // 3. Everything else (API calls, files): plain network. A failed API
  //    request surfaces as an app error — never a stale cached response.
});

/* Push: the payload is the JSON the server built (push.rs build_payload):
 * {type:'notification', id, title, body, tag, url}. `tag` is the
 * notification id — the OS REPLACES a same-tag notification, so a burst
 * collapses into one toast instead of a stack. */
self.addEventListener("push", (event) => {
  let data = {};
  try {
    data = event.data ? event.data.json() : {};
  } catch {
    data = event.data ? { title: "Deck", body: event.data.text() } : {};
  }
  const title = typeof data.title === "string" ? data.title : "Deck";
  const body = typeof data.body === "string" ? data.body : "";
  const tag = typeof data.tag === "string" ? data.tag : undefined;
  const url = typeof data.url === "string" ? data.url : "/";
  event.waitUntil(
    self.registration.showNotification(title, {
      body,
      tag,
      icon: "/icons/icon.svg",
      data: { url },
    }),
  );
});

/* Click: close the toast, then focus an existing client that is already
 * at the deep link; otherwise open a new window there. */
self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const url =
    (event.notification.data && event.notification.data.url) || "/";
  event.waitUntil(
    self.clients
      .matchAll({ type: "window", includeUncontrolled: true })
      .then((list) => {
        for (const client of list) {
          if (client.url === url && "focus" in client) {
            return client.focus();
          }
        }
        return self.clients.openWindow(url);
      })
      .catch((err) => console.debug("deck sw notificationclick:", err)),
  );
});
