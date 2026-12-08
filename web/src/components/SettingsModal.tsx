import { useEffect, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import { pushRegistration, pushSupported, syncPushSubscription } from "../push";
import { CloseIcon } from "./icons";

type OverrideChoice = "off" | "1h" | "4h" | "tomorrow";

/** C10a: the push opt-in's UI state. */
type PushUi =
  | "checking"
  | "unsupported"
  | "disabled-server"
  | "no-sw"
  | "prompt"
  | "subscribed"
  | "denied"
  | "error";

const PUSH_TEXT: Record<PushUi, string> = {
  checking: "Checking…",
  unsupported: "Push notifications are not supported in this browser.",
  "disabled-server": "Push is disabled on the server (no VAPID key configured).",
  "no-sw": "Push unavailable here — the service worker could not be registered (https is required).",
  prompt: "Off — notifications only arrive while the app is open.",
  subscribed: "On — notifications arrive even when the app is closed.",
  denied: "Blocked by the browser — re-allow notifications for this site in the address bar.",
  error: "Could not check push support.",
};

/** Start of tomorrow in local time (epoch ms) — "DND until tomorrow". */
function tomorrowStart(): number {
  const d = new Date();
  d.setDate(d.getDate() + 1);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/** Best-effort radio preselect from a stored override (heuristic). */
function pickChoice(until: number | null): OverrideChoice {
  if (until === null) return "off";
  const now = Date.now();
  if (until <= now + 4 * 3600_000 + 5 * 60_000) return "4h";
  if (until >= tomorrowStart() - 5 * 60_000) return "tomorrow";
  return "1h";
}

function overrideValue(c: OverrideChoice): number | null {
  const now = Date.now();
  switch (c) {
    case "1h":
      return now + 3600_000;
    case "4h":
      return now + 4 * 3600_000;
    case "tomorrow":
      return tomorrowStart();
    case "off":
      return null;
  }
}

/**
 * C6: personal settings modal — manual DND override (off / 1h / 4h / until
 * tomorrow), the daily DND schedule (blank = off), and the email digest
 * toggle. Saved with PUT /me/settings.
 *
 * C10a: a "Push notifications" opt-in. Web Push is the OUT-OF-BAND
 * channel — machine.ts is deliberately untouched (no new WS envelope);
 * push only reaches devices where no socket is open. The server is the
 * source of truth for subscriptions: nothing is stored locally.
 */
export function SettingsModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { api } = useAuth();
  const [override, setOverride] = useState<OverrideChoice>("off");
  const [dailyStart, setDailyStart] = useState("");
  const [dailyEnd, setDailyEnd] = useState("");
  const [digest, setDigest] = useState(true);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pushStatus, setPushStatus] = useState<PushUi>("checking");
  const [pushBusy, setPushBusy] = useState(false);

  // Load fresh settings each time the modal opens.
  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setLoading(true);
    setSaved(false);
    setError(null);
    api
      .getSettings()
      .then((s) => {
        if (cancelled) return;
        setOverride(pickChoice(s.dnd_override_until));
        setDailyStart(s.dnd_daily_start ?? "");
        setDailyEnd(s.dnd_daily_end ?? "");
        setDigest(s.email_digest);
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof ApiError ? e.message : "Could not load settings.");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, api]);

  // C10a: resolve the push opt-in's state whenever the modal opens:
  // browser support → server support (GET /me/vapid-public-key; 503 =
  // disabled) → permission → existing subscription.
  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setPushStatus("checking");
    setPushBusy(false);
    if (!pushSupported()) {
      setPushStatus("unsupported");
      return;
    }
    void (async () => {
      try {
        await api.getVapidPublicKey();
        if (cancelled) return;
        const perm = Notification.permission;
        if (perm === "denied") {
          setPushStatus("denied");
          return;
        }
        if (perm !== "granted") {
          setPushStatus("prompt");
          return;
        }
        // Granted: is there a registered service worker (insecure http
        // origins never register one) and a live subscription?
        const reg = await navigator.serviceWorker.getRegistration();
        if (cancelled) return;
        if (!reg) {
          setPushStatus("no-sw");
          return;
        }
        const sub = await reg.pushManager.getSubscription();
        if (!cancelled) setPushStatus(sub ? "subscribed" : "prompt");
      } catch (e) {
        if (cancelled) return;
        if (e instanceof ApiError && e.status === 503) setPushStatus("disabled-server");
        else setPushStatus("error");
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [open, api]);

  // C10a: ask for permission, subscribe with the server's VAPID key, and
  // store the subscription on the server (PUT). The app keeps no local
  // copy — the server upsert is the recovery path when browsers rotate
  // subscriptions.
  const enablePush = async () => {
    setPushBusy(true);
    setError(null);
    try {
      const perm = await Notification.requestPermission();
      if (perm !== "granted") {
        setPushStatus("denied");
        return;
      }
      try {
        await syncPushSubscription(api);
      } catch (swErr) {
        if (swErr instanceof ApiError) throw swErr;
        // SW registration failed (e.g. insecure origin).
        setPushStatus("no-sw");
        return;
      }
      setPushStatus("subscribed");
    } catch (e) {
      if (e instanceof ApiError && e.status === 503) setPushStatus("disabled-server");
      else setError(e instanceof ApiError ? e.message : "Could not enable push notifications.");
    } finally {
      setPushBusy(false);
    }
  };

  // C10a: unsubscribe locally and drop the server row. Permission
  // itself is left granted (the browser owns that) — the user can
  // re-enable in one click.
  const disablePush = async () => {
    setPushBusy(true);
    setError(null);
    try {
      const reg = await pushRegistration();
      const sub = await reg.pushManager.getSubscription();
      if (sub) {
        await sub.unsubscribe();
        await api.deletePushSubscription(sub.endpoint);
      }
      setPushStatus("prompt");
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Could not disable push notifications.");
    } finally {
      setPushBusy(false);
    }
  };

  const save = async () => {
    setSaving(true);
    setError(null);
    try {
      await api.updateSettings({
        dnd_override_until: overrideValue(override),
        dnd_daily_start: dailyStart || null,
        dnd_daily_end: dailyEnd || null,
        email_digest: digest,
      });
      setSaved(true);
      window.setTimeout(onClose, 500);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Could not save settings.");
    } finally {
      setSaving(false);
    }
  };

  if (!open) return null;

  const label = "block text-[11px] font-semibold tracking-wider text-ink-700 uppercase mb-1.5";
  const input =
    "rounded-lg border border-shell-600/60 bg-shell-800 px-2.5 py-1.5 text-sm text-ink-100 focus:border-brand-500/60 focus:outline-none";

  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center bg-shell-950/70 px-4" onClick={onClose}>
      <div
        className="w-full max-w-md rounded-2xl border border-shell-600/50 bg-shell-900 p-5 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-label="Settings"
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="text-sm font-semibold text-ink-100">Settings</h2>
          <button
            type="button"
            onClick={onClose}
            className="rounded-md p-1 text-ink-700 hover:bg-shell-750 hover:text-ink-300"
          >
            <CloseIcon className="h-4 w-4" />
          </button>
        </div>

        {loading ? (
          <p className="py-6 text-center text-xs text-ink-700">Loading…</p>
        ) : (
          <div className="flex flex-col gap-4">
            <fieldset>
              <legend className={label}>Do not disturb</legend>
              <div className="flex flex-col gap-1.5">
                {(
                  [
                    ["off", "Off"],
                    ["1h", "Muted for 1 hour"],
                    ["4h", "Muted for 4 hours"],
                    ["tomorrow", "Muted until tomorrow"],
                  ] as [OverrideChoice, string][]
                ).map(([value, text]) => (
                  <label key={value} className="flex cursor-pointer items-center gap-2 text-sm text-ink-300">
                    <input
                      type="radio"
                      name="dnd"
                      checked={override === value}
                      onChange={() => {
                        setOverride(value);
                        setSaved(false);
                      }}
                      className="accent-teal-500"
                    />
                    {text}
                  </label>
                ))}
              </div>
            </fieldset>

            <fieldset>
              <legend className={label}>Daily DND schedule (server time, blank = off)</legend>
              <div className="flex items-center gap-2">
                <input
                  type="time"
                  value={dailyStart}
                  onChange={(e) => {
                    setDailyStart(e.target.value);
                    setSaved(false);
                  }}
                  className={`${input} flex-1`}
                  aria-label="DND start"
                />
                <span className="text-xs text-ink-700">to</span>
                <input
                  type="time"
                  value={dailyEnd}
                  onChange={(e) => {
                    setDailyEnd(e.target.value);
                    setSaved(false);
                  }}
                  className={`${input} flex-1`}
                  aria-label="DND end"
                />
              </div>
            </fieldset>

            <fieldset>
              <label className="flex cursor-pointer items-center justify-between text-sm text-ink-300">
                <span>
                  Email digest
                  <span className="block text-[11px] text-ink-700">
                    One hourly email with unread notifications
                  </span>
                </span>
                <input
                  type="checkbox"
                  checked={digest}
                  onChange={(e) => {
                    setDigest(e.target.checked);
                    setSaved(false);
                  }}
                  className="h-4 w-4 accent-teal-500"
                />
              </label>
            </fieldset>

            {/* C10a: Web Push opt-in — out-of-band channel, server is the
                source of truth, nothing stored in this browser. */}
            <fieldset>
              <legend className={label}>Push notifications</legend>
              <div className="flex items-center justify-between gap-3">
                <span className="text-xs text-ink-500">{PUSH_TEXT[pushStatus]}</span>
                {pushStatus === "prompt" && (
                  <button
                    type="button"
                    onClick={() => void enablePush()}
                    disabled={pushBusy}
                    className="shrink-0 rounded-lg bg-brand-500 px-3 py-1.5 text-xs font-semibold text-shell-950 transition-colors hover:bg-brand-400 disabled:opacity-50"
                  >
                    {pushBusy ? "Working…" : "Enable"}
                  </button>
                )}
                {pushStatus === "subscribed" && (
                  <button
                    type="button"
                    onClick={() => void disablePush()}
                    disabled={pushBusy}
                    className="shrink-0 rounded-lg px-3 py-1.5 text-xs text-ink-500 transition-colors hover:bg-shell-750 disabled:opacity-50"
                  >
                    {pushBusy ? "Working…" : "Disable"}
                  </button>
                )}
              </div>
            </fieldset>

            {error && <p className="text-xs text-danger-300">{error}</p>}

            <div className="flex items-center justify-end gap-3 border-t border-shell-600/30 pt-3">
              {saved && <span className="text-xs text-brand-300">Saved</span>}
              <button
                type="button"
                onClick={onClose}
                className="rounded-lg px-3 py-1.5 text-xs text-ink-500 transition-colors hover:bg-shell-750"
              >
                Cancel
              </button>
              <button
                type="button"
                onClick={() => void save()}
                disabled={saving}
                className="rounded-lg bg-brand-500 px-3 py-1.5 text-xs font-semibold text-shell-950 transition-colors hover:bg-brand-400 disabled:opacity-50"
              >
                {saving ? "Saving…" : "Save"}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
