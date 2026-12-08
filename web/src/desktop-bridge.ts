// C10b: desktop bridge — emits the total unread count to the Tauri shell so
// the tray icon can show the unread badge.
//
// Mirrors push.ts's guarded feature-detection style: the browser path never
// imports or calls anything Tauri. @tauri-apps/api (~10 KB) IS a regular
// dependency, but it is only imported DYNAMICALLY when isTauriWindow(window)
// is true — in a plain browser the guard is false, the import never runs,
// and Vite code-splits it into a lazy chunk the browser build never
// requests, so the shipped bundle grows by ~nothing. (vitest is unaffected:
// the module has no top-level window access.)

/** Pure guard (extracted for unit testing): does this window-shaped object
 *  look like the Tauri 2 webview (the shell injects `__TAURI_INTERNALS__`)?
 *  Takes the object rather than `window` directly so tests can pass fakes. */
export function isTauriWindow(w: unknown): boolean {
  if (typeof w !== "object" || w === null) return false;
  const internals = (w as Record<string, unknown>).__TAURI_INTERNALS__;
  return internals !== undefined && internals !== null;
}

/** The live check: are we running inside the Tauri desktop shell? */
export function isTauri(): boolean {
  return typeof window !== "undefined" && isTauriWindow(window);
}

/** Emit the total unread count to the desktop shell (tray badge).
 *  No-op outside Tauri. Never throws: the shell is optional chrome —
 *  a transport failure must not break the UI. */
export async function emitUnread(count: number): Promise<void> {
  if (!isTauri()) return;
  try {
    const { emit } = await import("@tauri-apps/api/event");
    void emit("deck:unread", { count });
  } catch {
    // non-fatal (see above)
  }
}
