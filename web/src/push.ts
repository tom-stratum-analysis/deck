// C10a: Web Push client helpers.
//
// NOTE: Web Push is the OUT-OF-BAND channel. machine.ts / client.ts are
// deliberately unchanged — there is no new WS envelope; push only reaches
// devices where no socket is open, and the live socket stays the in-app
// truth. The server is the source of truth for subscriptions: the app
// stores nothing locally.

/** Decode the VAPID public key (base64url, no padding) into the
 *  Uint8Array `PushManager.subscribe` expects as `applicationServerKey`.
 *  The concrete `Uint8Array<ArrayBuffer>` annotation matters in TS ≥5.7:
 *  `applicationServerKey` takes a `BufferSource`, which excludes the
 *  generic `Uint8Array<ArrayBufferLike>`. */
export function urlBase64ToUint8Array(base64: string): Uint8Array<ArrayBuffer> {
  const padding = "=".repeat((4 - (base64.length % 4)) % 4);
  const b64 = (base64 + padding).replace(/-/g, "+").replace(/_/g, "/");
  const raw = atob(b64);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  return bytes;
}

/** The browser-side prerequisites for Web Push. Note: the standard API
 *  exposes pushManager on the *registration* (reg.pushManager), not on
 *  navigator — `navigator.pushManager` is a legacy Chrome-only property,
 *  so we don't probe for it. (An insecure http origin passes this check
 *  but has no service worker — the call sites handle that as "push
 *  unavailable here".) */
export function pushSupported(): boolean {
  return (
    "Notification" in window &&
    "serviceWorker" in navigator &&
    "PushManager" in window &&
    typeof navigator.serviceWorker?.register === "function"
  );
}

/** The current service-worker registration, registering it on demand if
 *  main.tsx's production registration has not run yet (dev server). */
export async function pushRegistration(): Promise<ServiceWorkerRegistration> {
  const existing = await navigator.serviceWorker.getRegistration();
  if (existing) return existing;
  return navigator.serviceWorker.register("/sw.js", { scope: "/" });
}

/** Subscribe this browser with the server's VAPID key and store the
 *  subscription (PUT). Re-subscribing with the same key is idempotent —
 *  the browser returns its current subscription and the server's
 *  upsert keeps a single row — so this is safe to run on every app boot. */
export async function syncPushSubscription(
  api: {
    getVapidPublicKey(): Promise<{ public_key: string }>;
    putPushSubscription(sub: {
      endpoint: string;
      keys: { p256dh: string; auth: string };
    }): Promise<void>;
  },
): Promise<void> {
  const { public_key } = await api.getVapidPublicKey();
  const reg = await pushRegistration();
  const sub = await reg.pushManager.subscribe({
    userVisibleOnly: true,
    applicationServerKey: urlBase64ToUint8Array(public_key),
  });
  // toJSON() is the wire form the server stores (endpoint + P-256 keys).
  // lib.dom types all three fields optional, so validate before use —
  // a real browser subscription always fills them.
  const json = sub.toJSON();
  const p256dh = json.keys?.p256dh;
  const auth = json.keys?.auth;
  if (!json.endpoint || !p256dh || !auth) {
    throw new Error("incomplete push subscription");
  }
  await api.putPushSubscription({
    endpoint: json.endpoint,
    keys: { p256dh, auth },
  });
}
