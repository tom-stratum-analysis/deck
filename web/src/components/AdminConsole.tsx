import { useCallback, useEffect, useState, type FormEvent } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type {
  ActivityPoint,
  AdminTeam,
  AdminUser,
  AnalyticsActivity,
  AnalyticsOverview,
  AuditEvent,
  BotRow,
  CompanySettings,
} from "../types";
import { utcDateLabel } from "../util";
import { CopyIcon, ShieldIcon } from "./icons";

type Tab = "users" | "teams" | "bots" | "audit" | "settings" | "analytics";

/** Shared small badge. */
function Badge({ tone, children }: { tone: "brand" | "neutral" | "danger"; children: string }) {
  const cls =
    tone === "brand"
      ? "border-brand-500/30 bg-brand-900/40 text-brand-300"
      : tone === "danger"
        ? "border-danger-400/30 bg-danger-400/10 text-danger-300"
        : "border-shell-600/50 bg-shell-800 text-ink-500";
  return (
    <span className={`rounded-full border px-2 py-px text-[10px] font-semibold tracking-wide ${cls}`}>
      {children}
    </span>
  );
}

function ErrorNote({ msg }: { msg: string | null }) {
  if (!msg) return null;
  return <p className="text-xs text-danger-300">{msg}</p>;
}

const th = "px-3 py-2 text-left text-[10px] font-semibold tracking-wider text-ink-700 uppercase";
const td = "px-3 py-2 text-sm text-ink-300";
const input =
  "w-full rounded-lg border border-shell-600/60 bg-shell-800 px-3 py-2 text-sm text-ink-100 placeholder:text-ink-700 focus:border-brand-500/60 focus:outline-none";
const primaryBtn =
  "rounded-lg bg-brand-500 px-3 py-1.5 text-xs font-semibold text-shell-950 transition-colors hover:bg-brand-400 disabled:opacity-50";
const ghostBtn =
  "rounded-md px-2 py-1 text-[11px] text-ink-500 transition-colors hover:bg-shell-750 hover:text-ink-300 disabled:cursor-default disabled:opacity-40";

function fmtWhen(iso: string | null): string {
  if (!iso) return "never";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? "never" : d.toLocaleString();
}

// ── Users tab ─────────────────────────────────────────────────────────────

function UsersTab() {
  const { api, user } = useAuth();
  const [q, setQ] = useState("");
  const [users, setUsers] = useState<AdminUser[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  // Invite form
  const [invEmail, setInvEmail] = useState("");
  const [invName, setInvName] = useState("");
  const [invRole, setInvRole] = useState<"member" | "admin">("member");
  const [inviting, setInviting] = useState(false);
  const [invError, setInvError] = useState<string | null>(null);
  const [invResult, setInvResult] = useState<{ email: string; name: string; tempPassword: string } | null>(null);
  const [copied, setCopied] = useState(false);
  /** Bumped after mutations to re-run the (debounced) fetch. */
  const [nonce, setNonce] = useState(0);

  // Debounced search (300 ms); also the initial load (empty query) and
  // post-mutation refreshes (via nonce).
  useEffect(() => {
    let cancelled = false;
    const t = window.setTimeout(() => {
      setLoading(true);
      setError(null);
      api
        .adminUsers(q.trim() || undefined)
        .then((u) => {
          if (!cancelled) setUsers(u);
        })
        .catch((e) => {
          if (!cancelled) setError(e instanceof ApiError ? e.message : "Could not load users.");
        })
        .finally(() => {
          if (!cancelled) setLoading(false);
        });
    }, 300);
    return () => {
      cancelled = true;
      window.clearTimeout(t);
    };
  }, [q, api, nonce]);

  const invite = async (e: FormEvent) => {
    e.preventDefault();
    setInviting(true);
    setInvError(null);
    setInvResult(null);
    setCopied(false);
    try {
      const res = await api.inviteUser({
        email: invEmail.trim(),
        display_name: invName.trim(),
        role: invRole,
      });
      setInvResult({ email: invEmail.trim(), name: invName.trim(), tempPassword: res.temp_password });
      setInvEmail("");
      setInvName("");
      setInvRole("member");
      setNonce((n) => n + 1);
    } catch (err) {
      setInvError(err instanceof ApiError ? err.message : "Invite failed.");
    } finally {
      setInviting(false);
    }
  };

  const act = async (fn: () => Promise<void>, id: string) => {
    setBusyId(id);
    setError(null);
    try {
      await fn();
      setNonce((n) => n + 1);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Action failed.");
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="flex flex-col gap-5">
      {/* Invite */}
      <form
        onSubmit={(e) => void invite(e)}
        className="rounded-xl border border-shell-600/40 bg-shell-850 p-4"
      >
        <h3 className="mb-3 text-xs font-semibold tracking-wider text-ink-500 uppercase">
          Invite a user
        </h3>
        <div className="flex flex-wrap items-center gap-2">
          <input
            value={invEmail}
            onChange={(e) => setInvEmail(e.target.value)}
            placeholder="email@example.com"
            type="email"
            required
            className={`${input} max-w-[220px]`}
          />
          <input
            value={invName}
            onChange={(e) => setInvName(e.target.value)}
            placeholder="Display name"
            required
            className={`${input} max-w-[180px]`}
          />
          <select
            value={invRole}
            onChange={(e) => setInvRole(e.target.value === "admin" ? "admin" : "member")}
            className={`${input} max-w-[110px]`}
            aria-label="Role"
          >
            <option value="member">member</option>
            <option value="admin">admin</option>
          </select>
          <button type="submit" disabled={inviting} className={primaryBtn}>
            {inviting ? "Inviting…" : "Invite"}
          </button>
        </div>
        <ErrorNote msg={invError} />
        {invResult && (
          <div className="mt-3 rounded-lg border border-brand-500/30 bg-brand-900/30 p-3">
            <p className="text-xs text-ink-300">
              <span className="font-semibold text-ink-100">{invResult.name}</span> (
              {invResult.email}) is invited. Share this temporary password — it is
              shown only once:
            </p>
            <div className="mt-2 flex items-center gap-2">
              <code className="rounded-md bg-shell-950 px-3 py-1.5 font-mono text-sm tracking-wider text-brand-300 select-all">
                {invResult.tempPassword}
              </code>
              <button
                type="button"
                onClick={() => {
                  void navigator.clipboard
                    .writeText(invResult.tempPassword)
                    .then(() => {
                      setCopied(true);
                      window.setTimeout(() => setCopied(false), 1500);
                    })
                    .catch(() => setCopied(false));
                }}
                className={`${ghostBtn} flex items-center gap-1`}
              >
                <CopyIcon className="h-3.5 w-3.5" />
                {copied ? "Copied" : "Copy"}
              </button>
            </div>
          </div>
        )}
      </form>

      {/* Directory */}
      <div>
        <input
          value={q}
          onChange={(e) => setQ(e.target.value)}
          placeholder="Search by name or email…"
          className={`${input} mb-3 max-w-sm`}
          aria-label="Search users"
        />
        <ErrorNote msg={error} />
        <div className="overflow-x-auto rounded-xl border border-shell-600/40">
          <table className="w-full border-collapse">
            <thead className="bg-shell-850">
              <tr>
                <th className={th}>Name</th>
                <th className={th}>Email</th>
                <th className={th}>Role</th>
                <th className={th}>Status</th>
                <th className={th}>Last login</th>
                <th className={`${th} text-right`}>Actions</th>
              </tr>
            </thead>
            <tbody>
              {loading && (
                <tr>
                  <td colSpan={6} className="px-3 py-6 text-center text-xs text-ink-700">
                    Loading…
                  </td>
                </tr>
              )}
              {!loading && users.length === 0 && (
                <tr>
                  <td colSpan={6} className="px-3 py-6 text-center text-xs text-ink-700">
                    No users match.
                  </td>
                </tr>
              )}
              {users.map((u, i) => {
                const self = u.id === user?.id;
                const disabled = u.disabled_at !== null;
                return (
                  <tr
                    key={u.id}
                    className={`border-t border-shell-600/20 transition-colors hover:bg-shell-750/60 ${
                      i % 2 === 1 ? "bg-shell-850/50" : ""
                    }`}
                  >
                    <td className={td}>
                      <span className="font-medium text-ink-100">{u.display_name}</span>
                      {u.is_bot && (
                        // C9: bot identities show up in the admin user list too.
                        <span className="ml-1.5">
                          <Badge tone="neutral">bot</Badge>
                        </span>
                      )}
                      {self && (
                        <span className="ml-1.5 text-[10px] text-ink-700">(you)</span>
                      )}
                    </td>
                    <td className={`${td} text-ink-500`}>{u.email}</td>
                    <td className={td}>
                      <Badge tone={u.role === "admin" ? "brand" : "neutral"}>{u.role}</Badge>
                    </td>
                    <td className={td}>
                      <Badge tone={disabled ? "danger" : "brand"}>
                        {disabled ? "disabled" : "active"}
                      </Badge>
                      {u.must_change_password && (
                        <span className="ml-1.5 text-[10px] text-warn-300">
                          must set password
                        </span>
                      )}
                    </td>
                    <td className={`${td} text-ink-500`}>{fmtWhen(u.last_login_at)}</td>
                    <td className={`${td} text-right whitespace-nowrap`}>
                      {!self && (
                        <>
                          <button
                            type="button"
                            disabled={busyId !== null}
                            onClick={() =>
                              void act(
                                () =>
                                  api.setUserRole(
                                    u.id,
                                    u.role === "admin" ? "member" : "admin",
                                  ),
                                    u.id,
                              )
                            }
                            className={ghostBtn}
                            title={u.role === "admin" ? "Demote to member" : "Promote to admin"}
                          >
                            {u.role === "admin" ? "Demote" : "Promote"}
                          </button>
                          <button
                            type="button"
                            disabled={busyId !== null}
                            onClick={() =>
                              void act(
                                () =>
                                  disabled
                                    ? api.enableUser(u.id)
                                    : api.deactivateUser(u.id),
                                u.id,
                              )
                            }
                            className={`${ghostBtn} ${disabled ? "text-brand-300" : "text-danger-300"}`}
                          >
                            {disabled ? "Enable" : "Deactivate"}
                          </button>
                        </>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}

// ── Teams tab ─────────────────────────────────────────────────────────────

function TeamsTab() {
  const { api } = useAuth();
  const [teams, setTeams] = useState<AdminTeam[]>([]);
  const [users, setUsers] = useState<AdminUser[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [name, setName] = useState("");
  const [memberIds, setMemberIds] = useState<ReadonlySet<string>>(new Set());
  const [adminIds, setAdminIds] = useState<ReadonlySet<string>>(new Set());
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  const load = useCallback(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    Promise.all([api.adminTeams(), api.adminUsers()])
      .then(([t, u]) => {
        if (cancelled) return;
        setTeams(t);
        setUsers(u);
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof ApiError ? e.message : "Could not load teams.");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api]);

  useEffect(() => load(), [load]);

  const toggle = (set: ReadonlySet<string>, id: string): Set<string> => {
    const next = new Set(set);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    return next;
  };

  const create = async (e: FormEvent) => {
    e.preventDefault();
    // An admin is always also a member (server enforces the subset too).
    const members = new Set<string>(memberIds);
    for (const a of adminIds) members.add(a);
    if (name.trim() === "" || members.size === 0) {
      setCreateError("Give the team a name and pick at least one member.");
      return;
    }
    setCreating(true);
    setCreateError(null);
    try {
      await api.createTeam({
        name: name.trim(),
        member_ids: [...members],
        admin_ids: [...adminIds],
      });
      setName("");
      setMemberIds(new Set());
      setAdminIds(new Set());
      load();
    } catch (err) {
      setCreateError(err instanceof ApiError ? err.message : "Could not create the team.");
    } finally {
      setCreating(false);
    }
  };

  const selectable = users.filter((u) => u.disabled_at === null);

  return (
    <div className="flex flex-col gap-5">
      <div className="rounded-xl border border-shell-600/40 bg-shell-850">
        <div className="border-b border-shell-600/30 px-4 py-2.5">
          <h3 className="text-xs font-semibold tracking-wider text-ink-500 uppercase">Teams</h3>
        </div>
        <ErrorNote msg={error} />
        {loading && <p className="px-4 py-5 text-xs text-ink-700">Loading…</p>}
        {!loading && teams.length === 0 && (
          <p className="px-4 py-5 text-xs text-ink-700">
            No teams yet — the company-wide 'general' channel always exists.
          </p>
        )}
        <table className="w-full border-collapse">
          <tbody>
            {teams.map((t, i) => (
              <tr
                key={t.id}
                className={`border-t border-shell-600/20 first:border-t-0 hover:bg-shell-750/60 ${
                  i % 2 === 1 ? "bg-shell-800/40" : ""
                }`}
              >
                <td className={td}>
                  <span className="font-medium text-ink-100">{t.name}</span>
                </td>
                <td className={`${td} text-right text-ink-500`}>
                  {t.member_count} member{t.member_count === 1 ? "" : "s"}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <form
        onSubmit={(e) => void create(e)}
        className="rounded-xl border border-shell-600/40 bg-shell-850 p-4"
      >
        <h3 className="mb-3 text-xs font-semibold tracking-wider text-ink-500 uppercase">
          Create a team
        </h3>
        <input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="Team name"
          className={`${input} mb-3 max-w-sm`}
        />
        <p className="mb-2 text-[11px] text-ink-700">
          Members (checkbox), team admins (shield — admins are always members):
        </p>
        <div className="mb-3 flex max-h-52 flex-col gap-0.5 overflow-y-auto rounded-lg border border-shell-600/40 bg-shell-900/60 p-2">
          {selectable.map((u) => (
            <label
              key={u.id}
              className="flex cursor-pointer items-center gap-3 rounded-md px-2 py-1 text-sm text-ink-300 hover:bg-shell-750"
            >
              <input
                type="checkbox"
                checked={memberIds.has(u.id)}
                onChange={() => {
                  const next = toggle(memberIds, u.id);
                  setMemberIds(next);
                  if (!next.has(u.id)) setAdminIds(toggle(toggle(adminIds, u.id), u.id));
                }}
                className="h-3.5 w-3.5 accent-teal-500"
              />
              <span className="min-w-0 flex-1 truncate">{u.display_name}</span>
              <input
                type="checkbox"
                checked={adminIds.has(u.id)}
                disabled={!memberIds.has(u.id)}
                onChange={() => setAdminIds(toggle(adminIds, u.id))}
                title="Team admin"
                className="h-3.5 w-3.5 accent-teal-500 disabled:opacity-30"
              />
            </label>
          ))}
          {selectable.length === 0 && (
            <p className="px-2 py-3 text-xs text-ink-700">No active users to add.</p>
          )}
        </div>
        <ErrorNote msg={createError} />
        <button type="submit" disabled={creating} className={primaryBtn}>
          {creating ? "Creating…" : "Create team"}
        </button>
      </form>
    </div>
  );
}

// ── Settings tab ──────────────────────────────────────────────────────────

function SettingsTab() {
  const { api } = useAuth();
  const [name, setName] = useState("");
  const [regOpen, setRegOpen] = useState(true);
  const [maxMb, setMaxMb] = useState("50");
  const [retentionDays, setRetentionDays] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    api
      .getCompanySettings()
      .then((s: CompanySettings) => {
        if (cancelled) return;
        setName(s.company_name);
        setRegOpen(s.registration_open);
        setMaxMb(String(s.max_upload_mb));
        // "" (empty) = null = keep forever.
        setRetentionDays(s.retention_days === null ? "" : String(s.retention_days));
      })
      .catch((e) => {
        if (!cancelled)
          setError(e instanceof ApiError ? e.message : "Could not load settings.");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api]);

  const save = async () => {
    const mb = Number(maxMb);
    if (!Number.isInteger(mb) || mb < 1 || mb > 1024) {
      setError("Max upload must be a whole number between 1 and 1024 (MB).");
      return;
    }
    // Empty = null (keep forever); otherwise a whole day count 1..=3650.
    let retentionDaysJson: number | null = null;
    if (retentionDays.trim() !== "") {
      const d = Number(retentionDays);
      if (!Number.isInteger(d) || d < 1 || d > 3650) {
        setError("Retention must be a whole number of days between 1 and 3650, or blank.");
        return;
      }
      retentionDaysJson = d;
    }
    setSaving(true);
    setError(null);
    try {
      await api.updateCompanySettings({
        company_name: name.trim() || "Company",
        registration_open: regOpen,
        max_upload_mb: mb,
        retention_days: retentionDaysJson,
      });
      setSaved(true);
      window.setTimeout(() => setSaved(false), 1500);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Could not save settings.");
    } finally {
      setSaving(false);
    }
  };

  if (loading) return <p className="py-6 text-xs text-ink-700">Loading…</p>;

  return (
    <div className="max-w-md rounded-xl border border-shell-600/40 bg-shell-850 p-4">
      <div className="flex flex-col gap-4">
        <label className="block text-sm text-ink-300">
          <span className="mb-1.5 block text-[11px] font-semibold tracking-wider text-ink-700 uppercase">
            Company name
          </span>
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            className={input}
          />
        </label>
        <label className="flex cursor-pointer items-center justify-between text-sm text-ink-300">
          <span>
            Registration open
            <span className="block text-[11px] text-ink-700">
              When off, POST /auth/register is rejected with 403
            </span>
          </span>
          <input
            type="checkbox"
            checked={regOpen}
            onChange={(e) => setRegOpen(e.target.checked)}
            className="h-4 w-4 accent-teal-500"
          />
        </label>
        <label className="block text-sm text-ink-300">
          <span className="mb-1.5 block text-[11px] font-semibold tracking-wider text-ink-700 uppercase">
            Max upload (MB)
          </span>
          <input
            type="number"
            min={1}
            max={1024}
            value={maxMb}
            onChange={(e) => setMaxMb(e.target.value)}
            className={`${input} max-w-[140px]`}
          />
        </label>
        <label className="block text-sm text-ink-300">
          <span className="mb-1.5 block text-[11px] font-semibold tracking-wider text-ink-700 uppercase">
            Retention (days, blank = keep forever)
          </span>
          <input
            type="number"
            min={1}
            max={3650}
            value={retentionDays}
            onChange={(e) => setRetentionDays(e.target.value)}
            placeholder="e.g. 90"
            className={`${input} max-w-[140px]`}
          />
          <span className="mt-1.5 block text-[11px] text-ink-700">
            A daily sweep deletes messages older than this; reactions and
            attachments' links cascade, file blobs are kept.
          </span>
        </label>
        <ErrorNote msg={error} />
        <div className="flex items-center justify-end gap-3 border-t border-shell-600/30 pt-3">
          {saved && <span className="text-xs text-brand-300">Saved</span>}
          <button
            type="button"
            onClick={() => void save()}
            disabled={saving}
            className={primaryBtn}
          >
            {saving ? "Saving…" : "Save"}
          </button>
        </div>
      </div>
    </div>
  );
}

// ── Audit tab (C7b) ───────────────────────────────────────────────────────

/** Action badge tone: security events stand out, the rest stay quiet. */
function actionTone(action: string): "brand" | "neutral" | "danger" {
  if (
    action === "auth.login_failed" ||
    action === "auth.refresh_replay" ||
    action === "admin.user_deactivated"
  ) {
    return "danger";
  }
  if (action === "retention.purged" || action === "admin.settings_changed") {
    return "brand";
  }
  return "neutral";
}

/** Local calendar date as YYYYMMDD for the export file name. */
function localDateStamp(d: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}`;
}

/**
 * C7b: audit-log viewer. Filters by exact action, pages older via
 * `next_before_id`, and downloads the full (capped) CSV. Rows are
 * append-only server-side — nothing here mutates them.
 */
function AuditTab() {
  const { api } = useAuth();
  const [actionFilter, setActionFilter] = useState("");
  const [appliedAction, setAppliedAction] = useState<string | null>(null);
  const [items, setItems] = useState<AuditEvent[]>([]);
  const [nextBeforeId, setNextBeforeId] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);

  const loadFirst = useCallback(
    async (action: string | null) => {
      setLoading(true);
      setError(null);
      try {
        const page = await api.auditLog(
          action ? { action, limit: 50 } : { limit: 50 },
        );
        setItems(page.items);
        setNextBeforeId(page.next_before_id);
      } catch (e) {
        setError(e instanceof ApiError ? e.message : "Could not load the audit log.");
      } finally {
        setLoading(false);
      }
    },
    [api],
  );

  useEffect(() => {
    void loadFirst(null);
  }, [loadFirst]);

  const search = (e: FormEvent) => {
    e.preventDefault();
    const a = actionFilter.trim();
    setAppliedAction(a === "" ? null : a);
    void loadFirst(a === "" ? null : a);
  };

  const loadOlder = async () => {
    if (nextBeforeId === null) return;
    setLoadingMore(true);
    setError(null);
    try {
      const page = await api.auditLog(
        appliedAction
          ? { action: appliedAction, limit: 50, before_id: nextBeforeId }
          : { limit: 50, before_id: nextBeforeId },
      );
      // Keyset pages never overlap; append older rows below the current ones.
      setItems((prev) => [...prev, ...page.items]);
      setNextBeforeId(page.next_before_id);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Could not load older rows.");
    } finally {
      setLoadingMore(false);
    }
  };

  const downloadCsv = async () => {
    setExporting(true);
    setError(null);
    try {
      const blob = await api.auditCsv(
        appliedAction ? { action: appliedAction } : {},
      );
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `deck-audit-${localDateStamp(new Date())}.csv`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "CSV export failed.");
    } finally {
      setExporting(false);
    }
  };

  return (
    <div className="flex flex-col gap-4">
      <form
        onSubmit={(e) => search(e)}
        className="flex flex-wrap items-center gap-2"
      >
        <input
          value={actionFilter}
          onChange={(e) => setActionFilter(e.target.value)}
          placeholder="Filter by action (e.g. auth.login_failed)"
          className={`${input} max-w-sm`}
          aria-label="Filter audit rows by action"
        />
        <button type="submit" className={primaryBtn}>
          Search
        </button>
        {appliedAction !== null && (
          <button
            type="button"
            className={ghostBtn}
            onClick={() => {
              setActionFilter("");
              setAppliedAction(null);
              void loadFirst(null);
            }}
          >
            Clear filter
          </button>
        )}
        <button
          type="button"
          disabled={exporting}
          onClick={() => void downloadCsv()}
          className={`${ghostBtn} border border-shell-600/50`}
          title="Download the audit log as CSV (up to 50 000 rows)"
        >
          {exporting ? "Exporting…" : "Download CSV"}
        </button>
      </form>

      <ErrorNote msg={error} />
      <div className="overflow-x-auto rounded-xl border border-shell-600/40">
        <table className="w-full border-collapse">
          <thead className="bg-shell-850">
            <tr>
              <th className={th}>Time</th>
              <th className={th}>Actor</th>
              <th className={th}>Action</th>
              <th className={th}>Target</th>
              <th className={th}>Meta</th>
            </tr>
          </thead>
          <tbody>
            {loading && (
              <tr>
                <td colSpan={5} className="px-3 py-6 text-center text-xs text-ink-700">
                  Loading…
                </td>
              </tr>
            )}
            {!loading && items.length === 0 && (
              <tr>
                <td colSpan={5} className="px-3 py-6 text-center text-xs text-ink-700">
                  No audit rows{appliedAction ? ` for '${appliedAction}'` : " yet"}.
                </td>
              </tr>
            )}
            {items.map((ev, i) => (
              <tr
                key={ev.id}
                className={`border-t border-shell-600/20 align-top hover:bg-shell-750/60 ${
                  i % 2 === 1 ? "bg-shell-850/50" : ""
                }`}
              >
                <td className={`${td} whitespace-nowrap text-ink-500`}>
                  {fmtWhen(ev.created_at)}
                </td>
                <td className={td}>
                  <span className="text-ink-100">
                    {ev.actor_email ?? (
                      <span className="text-ink-700 italic">unknown</span>
                    )}
                  </span>
                  <span className="ml-1.5">
                    <Badge tone={ev.actor_source === "user" ? "neutral" : "brand"}>
                      {ev.actor_source}
                    </Badge>
                  </span>
                </td>
                <td className={td}>
                  <Badge tone={actionTone(ev.action)}>{ev.action}</Badge>
                </td>
                <td className={`${td} whitespace-nowrap text-ink-500`}>
                  {ev.target_type ? (
                    <>
                      {ev.target_type}
                      {ev.target_id && <span className="text-ink-700"> {ev.target_id}</span>}
                    </>
                  ) : (
                    <span className="text-ink-700">—</span>
                  )}
                </td>
                <td className={`${td} min-w-[180px]`}>
                  <details className="text-[11px]">
                    <summary className="cursor-pointer text-ink-500 hover:text-ink-300">
                      {Object.keys(ev.meta).length > 0 ? "show" : "empty"}
                    </summary>
                    <pre className="mt-1 overflow-x-auto rounded-md bg-shell-950 p-2 font-mono text-[11px] text-ink-300">
                      {JSON.stringify(ev.meta, null, 2)}
                    </pre>
                  </details>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {nextBeforeId !== null && (
        <div className="flex justify-center">
          <button
            type="button"
            disabled={loadingMore}
            onClick={() => void loadOlder()}
            className={`${primaryBtn}`}
          >
            {loadingMore ? "Loading…" : "Load older"}
          </button>
        </div>
      )}
    </div>
  );
}

// ── Bots tab (C9) ─────────────────────────────────────────────────────────

/**
 * C9: bot identities + webhook tokens. The plaintext `deckbot_…` token is
 * returned by the server ONCE at create (only its SHA-256 is stored), so
 * the one-time copy box below is the last place it will ever appear.
 */
function BotsTab() {
  const { api } = useAuth();
  const [bots, setBots] = useState<BotRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  /** Bumped after mutations to re-run the fetch. */
  const [nonce, setNonce] = useState(0);

  // New-bot form + the one-time token reveal.
  const [name, setName] = useState("");
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [newToken, setNewToken] = useState<{ name: string; token: string } | null>(null);
  const [copied, setCopied] = useState(false);
  const [revoking, setRevoking] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    api
      .listBots()
      .then((b) => {
        if (!cancelled) setBots(b);
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof ApiError ? e.message : "Could not load bots.");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, nonce]);

  const create = async (e: FormEvent) => {
    e.preventDefault();
    const n = name.trim();
    if (!n) return;
    setCreating(true);
    setCreateError(null);
    try {
      const res = await api.createBot(n);
      setNewToken({ name: n, token: res.token });
      setName("");
      setNonce((x) => x + 1);
    } catch (err) {
      setCreateError(err instanceof ApiError ? err.message : "Create failed.");
    } finally {
      setCreating(false);
    }
  };

  const revoke = async (row: BotRow) => {
    // Deliberate action: the token dies immediately (confirm keeps it that way).
    if (!window.confirm(`Revoke the token for "${row.name}"? It stops working immediately.`)) return;
    setRevoking(row.id);
    setError(null);
    try {
      await api.revokeBot(row.id);
      setNonce((x) => x + 1);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Revoke failed.");
    } finally {
      setRevoking(null);
    }
  };

  return (
    <div className="flex flex-col gap-5">
      {/* New bot */}
      <form
        onSubmit={(e) => void create(e)}
        className="rounded-xl border border-shell-600/40 bg-shell-850 p-4"
      >
        <h3 className="mb-3 text-xs font-semibold tracking-wider text-ink-500 uppercase">
          New bot
        </h3>
        <div className="flex flex-wrap items-center gap-2">
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="ci-bot"
            required
            maxLength={100}
            className={`${input} max-w-[220px]`}
          />
          <button type="submit" disabled={creating || !name.trim()} className={primaryBtn}>
            {creating ? "Creating…" : "Create bot"}
          </button>
        </div>
        <ErrorNote msg={createError} />
        {newToken && (
          <div className="mt-3 rounded-lg border border-brand-500/30 bg-brand-900/30 p-3">
            <p className="text-xs text-warn-300">
              <span className="font-semibold text-ink-100">{newToken.name}</span> is created.
              Copy its webhook token now — it is shown only once:
            </p>
            <div className="mt-2 flex items-center gap-2">
              <code className="rounded-md bg-shell-950 px-3 py-1.5 font-mono text-sm tracking-wider text-brand-300 select-all">
                {newToken.token}
              </code>
              <button
                type="button"
                onClick={() => {
                  void navigator.clipboard
                    .writeText(newToken.token)
                    .then(() => {
                      setCopied(true);
                      window.setTimeout(() => setCopied(false), 1500);
                    })
                    .catch(() => setCopied(false));
                }}
                className={`${ghostBtn} flex items-center gap-1`}
              >
                <CopyIcon className="h-3.5 w-3.5" />
                {copied ? "Copied" : "Copy"}
              </button>
            </div>
            <p className="mt-2 text-[11px] break-all text-ink-500">
              Post as this bot: <code className="font-mono">POST /bot/messages</code> with{" "}
              <code className="font-mono">Authorization: Bearer &lt;token&gt;</code> and a
              <code className="font-mono"> {"{ channel, text }"}</code> body.
            </p>
          </div>
        )}
      </form>

      {/* Bot list */}
      <div>
        <ErrorNote msg={error} />
        <div className="overflow-x-auto rounded-xl border border-shell-600/40">
          <table className="w-full border-collapse">
            <thead className="bg-shell-850">
              <tr>
                <th className={th}>Name</th>
                <th className={th}>Bot user</th>
                <th className={th}>Created</th>
                <th className={th}>Status</th>
                <th className={`${th} text-right`}>Actions</th>
              </tr>
            </thead>
            <tbody>
              {loading && (
                <tr>
                  <td colSpan={5} className="px-3 py-6 text-center text-xs text-ink-700">
                    Loading…
                  </td>
                </tr>
              )}
              {!loading && bots.length === 0 && (
                <tr>
                  <td colSpan={5} className="px-3 py-6 text-center text-xs text-ink-700">
                    No bots yet — create one above.
                  </td>
                </tr>
              )}
              {bots.map((b, i) => (
                <tr
                  key={b.id}
                  className={`border-t border-shell-600/20 transition-colors hover:bg-shell-750/60 ${
                    i % 2 === 1 ? "bg-shell-850/50" : ""
                  }`}
                >
                  <td className={td}>
                    <span className="font-medium text-ink-100">{b.name}</span>
                  </td>
                  <td className={`${td} text-ink-500`}>{b.bot_user.display_name}</td>
                  <td className={`${td} text-ink-500`}>{fmtWhen(b.created_at)}</td>
                  <td className={td}>
                    <Badge tone={b.revoked_at === null ? "brand" : "neutral"}>
                      {b.revoked_at === null ? "active" : "revoked"}
                    </Badge>
                    {b.revoked_at !== null && (
                      <span className="ml-1.5 text-[10px] text-ink-700">
                        {fmtWhen(b.revoked_at)}
                      </span>
                    )}
                  </td>
                  <td className={`${td} text-right whitespace-nowrap`}>
                    {b.revoked_at === null && (
                      <button
                        type="button"
                        disabled={revoking === b.id}
                        onClick={() => void revoke(b)}
                        className="rounded-md px-2 py-1 text-[11px] text-danger-300 transition-colors hover:bg-danger-400/10 disabled:cursor-default disabled:opacity-40"
                      >
                        {revoking === b.id ? "Revoking…" : "Revoke"}
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}

// ── Analytics tab (C12b) ──────────────────────────────────────────────────

/** One labeled stat card in the overview grid. */
function StatCard({ label, value }: { label: string; value: string | number }) {
  return (
    <div className="rounded-xl border border-shell-600/40 bg-shell-850 p-4">
      <p className="text-[10px] font-semibold tracking-wider text-ink-700 uppercase">
        {label}
      </p>
      <p className="mt-1 text-2xl font-semibold text-ink-100 tabular-nums">{value}</p>
    </div>
  );
}

/**
 * C12b: daily-activity chart — pure CSS, no chart library: 14/30/90 bars
 * is all a flex row of divs with % heights (of the window max) needs, and
 * it keeps the bundle lean. The native `title` tooltip carries the exact
 * per-day message + user counts; x-axis labels are sparse (~8 across, the
 * first/last pinned to the edges) so a 90-day window stays legible.
 */
function ActivityBars({ series }: { series: ActivityPoint[] }) {
  const max = series.reduce((m, p) => Math.max(m, p.messages), 1);
  const step = Math.max(1, Math.ceil(series.length / 8));
  return (
    <div>
      <div className="flex h-40 items-end gap-px">
        {series.map((p) => (
          <div
            key={p.date}
            className={`min-w-0 flex-1 rounded-t-sm transition-colors ${
              p.messages === 0
                ? "bg-shell-700"
                : "bg-brand-500/80 hover:bg-brand-400"
            }`}
            style={{ height: `${p.messages === 0 ? 2 : Math.max(4, (p.messages / max) * 100)}%` }}
            title={`${p.date}: ${p.messages} messages / ${p.users} users`}
          />
        ))}
      </div>
      <div className="relative mt-1 h-4">
        {series.map((p, i) => {
          const isLast = i === series.length - 1;
          // Skip a last-day label that would crowd the previous one.
          if (isLast && (series.length - 1) % step < step / 2) return null;
          if (!isLast && i % step !== 0) return null;
          const shift =
            i === 0 ? "" : isLast ? "-translate-x-full" : "-translate-x-1/2";
          return (
            <span
              key={p.date}
              className={`absolute whitespace-nowrap text-[9px] text-ink-700 ${shift}`}
              style={{ left: `${((i + 0.5) / series.length) * 100}%` }}
            >
              {utcDateLabel(p.date)}
            </span>
          );
        })}
      </div>
    </div>
  );
}

/**
 * C12b: read-only analytics — headline stat cards + top channels + the
 * daily-activity strip. Fetches only on tab activation (this component
 * mounts only when the Analytics tab is selected) with a manual Refresh.
 */
function AnalyticsTab() {
  const { api } = useAuth();
  const [overview, setOverview] = useState<AnalyticsOverview | null>(null);
  const [activity, setActivity] = useState<AnalyticsActivity | null>(null);
  const [days, setDays] = useState(30);
  /** Best-effort channel_id -> name map for the top-channels list. */
  const [channelNames, setChannelNames] = useState<ReadonlyMap<string, string>>(new Map());
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setRefreshing(true);
    setError(null);
    try {
      const [ov, act] = await Promise.all([
        api.analyticsOverview(),
        api.analyticsActivity(days),
      ]);
      setOverview(ov);
      setActivity(act);
      // Names are a display nicety: a private channel this admin isn't in
      // simply falls back to its short id, so failure here is not an error.
      try {
        const chs = await api.channels();
        setChannelNames(new Map(chs.map((c) => [c.id, c.name])));
      } catch {
        setChannelNames(new Map());
      }
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Could not load analytics.");
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  }, [api, days]);

  useEffect(() => {
    void load();
  }, [load]);

  if (loading) return <p className="py-6 text-xs text-ink-700">Loading…</p>;

  return (
    <div className="flex flex-col gap-5">
      <ErrorNote msg={error} />

      {overview && (
        <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-5">
          <StatCard label="Messages today" value={overview.messages_today} />
          <StatCard label="Messages · 7d" value={overview.messages_7d} />
          <StatCard label="Messages · 30d" value={overview.messages_30d} />
          <StatCard label="Active users · 7d" value={overview.active_users_7d} />
          <StatCard label="Active users · 30d" value={overview.active_users_30d} />
          <StatCard label="New users · 30d" value={overview.new_users_30d} />
          <StatCard
            label="Channels · 30d / total"
            value={`${overview.channels_active_30d} / ${overview.channels_total}`}
          />
          <StatCard label="Bots" value={overview.bots_total} />
          <StatCard label="Open requests" value={overview.requests_open} />
        </div>
      )}

      {overview && overview.top_channels_30d.length > 0 && (
        <div className="rounded-xl border border-shell-600/40 bg-shell-850">
          <div className="border-b border-shell-600/30 px-4 py-2.5">
            <h3 className="text-xs font-semibold tracking-wider text-ink-500 uppercase">
              Top channels · 30d
            </h3>
          </div>
          <ul className="divide-y divide-shell-600/20">
            {overview.top_channels_30d.map((c, i) => {
              const name = channelNames.get(c.channel_id);
              return (
                <li key={c.channel_id} className="flex items-center gap-3 px-4 py-2">
                  <span className="w-5 text-right text-[11px] text-ink-700 tabular-nums">
                    {i + 1}
                  </span>
                  <span
                    className="min-w-0 flex-1 truncate text-sm text-ink-300"
                    title={name ? c.channel_id : name ?? c.channel_id}
                  >
                    {name ? `#${name}` : c.channel_id.slice(0, 8)}
                  </span>
                  <span className="text-sm text-ink-500 tabular-nums">
                    {c.message_count.toLocaleString()}
                  </span>
                </li>
              );
            })}
          </ul>
        </div>
      )}

      {activity && (
        <div className="rounded-xl border border-shell-600/40 bg-shell-850 p-4">
          <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-xs font-semibold tracking-wider text-ink-500 uppercase">
              Daily activity
            </h3>
            <div className="flex items-center gap-1">
              {[14, 30, 90].map((d) => (
                <button
                  key={d}
                  type="button"
                  onClick={() => setDays(d)}
                  className={`rounded-md px-2.5 py-1 text-[11px] font-medium transition-colors ${
                    days === d
                      ? "bg-shell-700/80 text-ink-100"
                      : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
                  }`}
                >
                  {d}d
                </button>
              ))}
              <button
                type="button"
                disabled={refreshing}
                onClick={() => void load()}
                className={`${ghostBtn} ml-2 border border-shell-600/50`}
                title="Refresh analytics"
              >
                {refreshing ? "Refreshing…" : "Refresh"}
              </button>
            </div>
          </div>
          <ActivityBars series={activity.series} />
        </div>
      )}
    </div>
  );
}

// ── Console ───────────────────────────────────────────────────────────────

/**
 * C6: admin console — Users (invite / role / status), Teams (create + list),
 * and company Settings. Only rendered when user.role === 'admin'; the server
 * 403s every /admin route for anyone else.
 */
export function AdminConsole() {
  const [tab, setTab] = useState<Tab>("users");
  const tabBtn = (t: Tab, label: string) => (
    <button
      type="button"
      onClick={() => setTab(t)}
      className={`rounded-md px-3 py-1.5 text-xs font-medium transition-colors ${
        tab === t
          ? "bg-shell-700/80 text-ink-100"
          : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
      }`}
    >
      {label}
    </button>
  );

  return (
    <div className="flex h-full min-h-0 flex-col bg-shell-900">
      <header className="flex h-14 shrink-0 items-center gap-3 border-b border-shell-600/30 px-4">
        <ShieldIcon className="h-4.5 w-4.5 shrink-0 text-brand-300" />
        <h1 className="text-[15px] font-semibold tracking-wide text-ink-100">Admin</h1>
        <nav className="ml-6 flex items-center gap-1">
          {tabBtn("users", "Users")}
          {tabBtn("teams", "Teams")}
          {tabBtn("bots", "Bots")}
          {tabBtn("audit", "Audit")}
          {tabBtn("settings", "Settings")}
          {tabBtn("analytics", "Analytics")}
        </nav>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto p-5">
        {tab === "users" && <UsersTab />}
        {tab === "teams" && <TeamsTab />}
        {tab === "bots" && <BotsTab />}
        {tab === "audit" && <AuditTab />}
        {tab === "settings" && <SettingsTab />}
        {tab === "analytics" && <AnalyticsTab />}
      </div>
    </div>
  );
}
