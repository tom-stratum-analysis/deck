import { useEffect, useState } from "react";
import { useAuth } from "./auth";
import { Shell } from "./components/Shell";
import { LoginPage } from "./components/LoginPage";
import { ChangePassword } from "./components/ChangePassword";
import { LogoMark } from "./components/icons";
import { pushSupported, syncPushSubscription } from "./push";

export function App() {
  const { user, ready, api } = useAuth();

  // C10a: Web Push re-sync on app boot. Browsers rotate push
  // subscriptions silently (storage eviction, app updates), so a user who
  // already granted permission re-subscribes idempotently on every boot —
  // the server's upsert always converges on the current endpoint.
  // Strictly best-effort: push disabled server-side (503), unsupported
  // browser, or no service worker (insecure origin) all just skip — push
  // must never break the app itself.
  const userId = user?.id;
  useEffect(() => {
    if (!userId || !pushSupported() || Notification.permission !== "granted") return;
    let cancelled = false;
    void (async () => {
      try {
        await syncPushSubscription(api);
      } catch (err) {
        if (!cancelled) console.debug("push re-sync skipped:", err);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [userId, api]);

  // C11: voice huddle status (boot probe, same posture as the push
  // re-sync): the TopBar's mic button is visible ONLY when the server says
  // voice is configured. Best-effort — a failed probe just keeps the
  // button hidden.
  const [huddleEnabled, setHuddleEnabled] = useState(false);
  useEffect(() => {
    if (!userId) return;
    let cancelled = false;
    api
      .huddleStatus()
      .then((s) => {
        if (!cancelled) setHuddleEnabled(s.enabled);
      })
      .catch(() => {
        // non-fatal: voice stays hidden until the next boot
      });
    return () => {
      cancelled = true;
    };
  }, [userId, api]);

  if (!ready) {
    return (
      <div className="flex h-full items-center justify-center bg-shell-950">
        <div className="flex flex-col items-center gap-3 text-ink-500">
          <LogoMark className="h-10 w-10 animate-pulse text-brand-400" />
          <span className="text-sm font-medium tracking-widest uppercase">Deck</span>
        </div>
      </div>
    );
  }

  if (!user) return <LoginPage />;
  // C6: invited accounts must pick a real password before seeing the app.
  if (user.must_change_password) return <ChangePassword />;
  return <Shell huddleEnabled={huddleEnabled} />;
}
