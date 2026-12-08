import { useState, type FormEvent } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import { LogoMark, LogoutIcon } from "./icons";

/**
 * C6: forced password change — shown when user.must_change_password is set
 * (admin invites). Replaces the Shell until the change lands; the server
 * invalidates every other session and hands back a fresh token pair.
 */
export function ChangePassword() {
  const { changePassword, logout, user } = useAuth();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (next.length < 8) {
      setError("New password must be at least 8 characters.");
      return;
    }
    if (next !== confirm) {
      setError("New passwords do not match.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await changePassword(current, next);
      // On success the auth context adopts the fresh pair and App re-renders
      // into the Shell (must_change_password is now false server-side).
    } catch (err) {
      setError(err instanceof ApiError ? err.message : "Could not change the password.");
      setBusy(false);
    }
  };

  const input =
    "w-full rounded-lg border border-shell-600/60 bg-shell-800 px-3 py-2 text-sm text-ink-100 placeholder:text-ink-700 focus:border-brand-500/60 focus:outline-none";

  return (
    <div className="flex h-full items-center justify-center bg-shell-950 px-4">
      <div className="w-full max-w-sm rounded-2xl border border-shell-600/40 bg-shell-900 p-6 shadow-2xl">
        <div className="mb-5 flex flex-col items-center gap-2">
          <LogoMark className="h-9 w-9 text-brand-400" />
          <h1 className="text-base font-semibold text-ink-100">Choose a new password</h1>
          <p className="text-center text-xs text-ink-700">
            Your account was created by an admin. For security, set your own
            {user ? ` password, ${user.display_name}.` : " password."}
          </p>
        </div>
        <form onSubmit={(e) => void submit(e)} className="flex flex-col gap-3">
          <input
            type="password"
            value={current}
            onChange={(e) => setCurrent(e.target.value)}
            placeholder="Current (temporary) password"
            autoComplete="current-password"
            className={input}
            required
          />
          <input
            type="password"
            value={next}
            onChange={(e) => setNext(e.target.value)}
            placeholder="New password (8+ characters)"
            autoComplete="new-password"
            className={input}
            required
            minLength={8}
          />
          <input
            type="password"
            value={confirm}
            onChange={(e) => setConfirm(e.target.value)}
            placeholder="Repeat new password"
            autoComplete="new-password"
            className={input}
            required
          />
          {error && <p className="text-xs text-danger-300">{error}</p>}
          <button
            type="submit"
            disabled={busy}
            className="mt-1 rounded-lg bg-brand-500 px-3 py-2 text-sm font-semibold text-shell-950 transition-colors hover:bg-brand-400 disabled:opacity-50"
          >
            {busy ? "Saving…" : "Set new password"}
          </button>
        </form>
        <button
          type="button"
          onClick={() => void logout()}
          className="mt-4 flex w-full items-center justify-center gap-1.5 rounded-lg px-3 py-1.5 text-xs text-ink-700 transition-colors hover:bg-shell-750 hover:text-ink-300"
        >
          <LogoutIcon className="h-3.5 w-3.5" /> Sign out
        </button>
      </div>
    </div>
  );
}
