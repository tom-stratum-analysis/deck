import { useState, type FormEvent } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import { LogoMark } from "./icons";

type Mode = "login" | "register";

export function LoginPage() {
  const { login, register } = useAuth();
  const [mode, setMode] = useState<Mode>("login");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      if (mode === "login") {
        await login(email, password);
      } else {
        await register(email, password, displayName);
      }
      // success: the auth context flips and the shell renders
    } catch (err) {
      setError(err instanceof ApiError ? err.message : "Something went wrong — try again.");
      setBusy(false);
    }
  }

  function switchMode() {
    setMode((m) => (m === "login" ? "register" : "login"));
    setError(null);
  }

  return (
    <div className="flex h-full items-center justify-center bg-shell-950 px-4">
      <div className="w-full max-w-sm rounded-2xl border border-shell-600/40 bg-shell-850 p-8 shadow-2xl shadow-black/40">
        <div className="mb-8 flex flex-col items-center gap-3">
          <LogoMark className="h-11 w-11 text-brand-400" />
          <h1 className="text-lg font-semibold tracking-widest text-ink-100 uppercase">Deck</h1>
          <p className="text-xs text-ink-700">
            {mode === "login" ? "Sign in to your workspace" : "Create the first account"}
          </p>
        </div>

        <form onSubmit={(e) => void submit(e)} className="flex flex-col gap-4">
          {mode === "register" && (
            <Field label="Display name" value={displayName} onChange={setDisplayName} autoComplete="name" placeholder="Ada Lovelace" />
          )}
          <Field label="Email" value={email} onChange={setEmail} type="email" autoComplete="email" placeholder="you@company" />
          <Field
            label="Password"
            value={password}
            onChange={setPassword}
            type="password"
            autoComplete={mode === "login" ? "current-password" : "new-password"}
            placeholder="••••••••"
          />

          {error && (
            <p className="rounded-lg border border-danger-400/30 bg-danger-400/10 px-3 py-2 text-xs text-danger-300">
              {error}
            </p>
          )}

          <button
            type="submit"
            disabled={busy || !email || !password || (mode === "register" && !displayName)}
            className="mt-1 rounded-lg bg-brand-500 px-4 py-2.5 text-sm font-semibold text-shell-950 transition-colors hover:bg-brand-400 disabled:cursor-not-allowed disabled:opacity-40"
          >
            {busy ? "Working…" : mode === "login" ? "Sign in" : "Create account"}
          </button>
        </form>

        <button
          type="button"
          onClick={switchMode}
          className="mt-6 w-full text-center text-xs text-ink-700 transition-colors hover:text-ink-500"
        >
          {mode === "login" ? "No account yet? Create one" : "Have an account? Sign in"}
        </button>
      </div>
    </div>
  );
}

function Field({
  label,
  value,
  onChange,
  type = "text",
  placeholder,
  autoComplete,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  type?: string;
  placeholder?: string;
  autoComplete?: string;
}) {
  return (
    <label className="block">
      <span className="mb-1.5 block text-xs font-medium tracking-wide text-ink-500">{label}</span>
      <input
        type={type}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        autoComplete={autoComplete}
        spellCheck={false}
        className="w-full rounded-lg border border-shell-600/60 bg-shell-800 px-3 py-2 text-sm text-ink-100 outline-none transition placeholder:text-ink-700 focus:border-brand-400/60 focus:ring-2 focus:ring-brand-400/25"
      />
    </label>
  );
}
