import { useEffect, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import { CloseIcon } from "./icons";

type OverrideChoice = "off" | "1h" | "4h" | "tomorrow";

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
