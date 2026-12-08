import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type { DirectoryUser, RequestItem, RequestKind, RequestStatus } from "../types";
import { timeAgo } from "../util";
import { LightbulbIcon, SendIcon } from "./icons";

/**
 * C8a: the visible backlog board — the feature/bug request queue.
 *
 * Five status columns (pending / accepted / in-progress / done / declined),
 * status + kind filter chips, an upvote pill on every card (one vote per
 * user, toggled optimistically), and — for admins — inline triage controls
 * (status, assignee, close reason). Data comes from GET /requests; the
 * user-lane `request_update` WS frame only bumps `refreshKey` (the frame
 * carries no card payload), and the board refetches: the server stays the
 * single source of truth, so an optimistic vote or triage that fails is
 * healed by the same refetch.
 */

const STATUSES: RequestStatus[] = ["pending", "accepted", "in_progress", "done", "declined"];
const KINDS: RequestKind[] = ["feature", "bug", "question"];

const STATUS_LABEL: Record<RequestStatus, string> = {
  pending: "Pending",
  accepted: "Accepted",
  in_progress: "In progress",
  done: "Done",
  declined: "Declined",
};

const KIND_BADGE: Record<RequestKind, string> = {
  feature: "border-violet-500/30 bg-violet-500/15 text-violet-300",
  bug: "border-rose-500/30 bg-rose-500/15 text-rose-300",
  question: "border-amber-500/30 bg-amber-500/15 text-amber-300",
};

const MAX_TITLE = 200;
const MAX_BODY = 20000;

function Chip({ active, onClick, children }: { active: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`shrink-0 rounded-full border px-2.5 py-0.5 text-[11px] font-medium transition-colors ${
        active
          ? "border-brand-500/50 bg-brand-500/15 text-brand-300"
          : "border-shell-600/50 text-ink-500 hover:border-shell-500 hover:text-ink-300"
      }`}
    >
      {children}
    </button>
  );
}

function RequestCard({
  r,
  users,
  isAdmin,
  onVote,
  onTriageStatus,
  onAssignee,
  error,
}: {
  r: RequestItem;
  users: DirectoryUser[];
  isAdmin: boolean;
  onVote: (r: RequestItem) => void;
  /** `closeReason` is set only when transitioning INTO a terminal state:
   * the server rejects same-status re-patches from terminal, so the reason
   * must ride the same PATCH as the close. */
  onTriageStatus: (r: RequestItem, status: RequestStatus, closeReason?: string | null) => void;
  onAssignee: (r: RequestItem, assigneeId: string) => void;
  error: string;
}) {
  const [expanded, setExpanded] = useState(false);
  // Admin picked done/declined but hasn't confirmed the reason yet: the
  // terminal PATCH is deferred until the input commits (see above).
  const [pendingClose, setPendingClose] = useState<RequestStatus | null>(null);
  const [reasonDraft, setReasonDraft] = useState("");
  const terminal = r.status === "done" || r.status === "declined";
  // Locked = the SERVER says terminal: transitions are one-way, so the
  // controls go read-only (any patch would 409 anyway).
  const locked = r.closed_at !== null;
  const committing = pendingClose !== null;
  const shownStatus = committing ? pendingClose : r.status;

  const commitClose = () => {
    if (!committing) return;
    onTriageStatus(r, pendingClose as RequestStatus, reasonDraft.trim() || null);
    setPendingClose(null);
    setReasonDraft("");
  };

  return (
    <div
      data-request-id={r.id}
      className="scroll-m-8 rounded-lg border border-shell-600/40 bg-shell-850 p-3 transition-colors hover:border-shell-500/60"
    >
      <div className="flex items-start gap-2">
        <button
          type="button"
          onClick={() => onVote(r)}
          aria-pressed={r.viewer_voted}
          title={r.viewer_voted ? "Remove your upvote" : "Upvote this request"}
          className={`flex h-fit shrink-0 items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-bold tabular-nums transition-colors ${
            r.viewer_voted
              ? "border-brand-500/60 bg-brand-500/20 text-brand-300"
              : "border-shell-600/60 text-ink-500 hover:border-brand-500/40 hover:text-brand-300"
          }`}
        >
          <span aria-hidden="true">▲</span>
          {r.vote_count}
        </button>
        <div className="min-w-0 flex-1">
          <button
            type="button"
            onClick={() => setExpanded((e) => !e)}
            className="block w-full text-left"
            title={expanded ? "Collapse" : "Expand"}
          >
            <span className="block truncate text-[13px] font-medium text-ink-100">{r.title}</span>
          </button>
          <div className="mt-1 flex flex-wrap items-center gap-1.5">
            <span
              className={`rounded-sm border px-1.5 py-px text-[9px] font-semibold tracking-wider uppercase ${KIND_BADGE[r.kind] ?? ""}`}
            >
              {r.kind}
            </span>
            <span className="text-[10px] text-ink-700" title={`filed by ${r.requester_email ?? "unknown"}`}>
              {r.requester_email ?? "—"}
            </span>
            <span className="text-[10px] text-ink-700 tabular-nums">{timeAgo(r.created_at)}</span>
            {r.assignee_name && (
              <span className="text-[10px] text-ink-500" title={`assigned to ${r.assignee_name}`}>
                → {r.assignee_name}
              </span>
            )}
          </div>
          {r.body && (
            <p
              className={`mt-1.5 text-xs leading-relaxed whitespace-pre-wrap text-ink-500 ${
                expanded ? "" : "line-clamp-3"
              }`}
            >
              {r.body}
            </p>
          )}
        </div>
      </div>
      {terminal && r.close_reason && (
        <p className="mt-1.5 border-l-2 border-shell-600/60 pl-2 text-[10px] text-ink-700">
          {r.close_reason}
        </p>
      )}
      {/* Admin triage — hidden from non-admins (the server re-checks the
       * role regardless; this is presentation, not authorization). */}
      {isAdmin && (
        <div className={`mt-2 flex flex-wrap items-center gap-1.5 ${locked ? "opacity-50" : ""}`}>
          <select
            value={shownStatus}
            disabled={locked || committing}
            onChange={(e) => {
              const st = e.target.value as RequestStatus;
              if (st === "done" || st === "declined") {
                // Two-step close: ask for the reason first (it must ride the
                // same PATCH as the terminal transition).
                setPendingClose(st);
                setReasonDraft("");
              } else {
                onTriageStatus(r, st);
              }
            }}
            className="rounded-md border border-shell-600/60 bg-shell-800 px-1.5 py-0.5 text-[11px] text-ink-300 disabled:cursor-default"
            title="Triage status (admin)"
          >
            {STATUSES.map((s) => (
              <option key={s} value={s}>
                {STATUS_LABEL[s]}
              </option>
            ))}
          </select>
          <select
            value={r.assignee_id ?? ""}
            disabled={locked || committing}
            onChange={(e) => onAssignee(r, e.target.value)}
            className="max-w-36 truncate rounded-md border border-shell-600/60 bg-shell-800 px-1.5 py-0.5 text-[11px] text-ink-300 disabled:cursor-default"
            title="Assign to (admin)"
          >
            <option value="">Unassigned</option>
            {users.map((u) => (
              <option key={u.id} value={u.id}>
                {u.display_name}
              </option>
            ))}
          </select>
          {committing && (
            <>
              <input
                type="text"
                autoFocus
                value={reasonDraft}
                maxLength={500}
                placeholder="close reason (optional)"
                onChange={(e) => setReasonDraft(e.target.value)}
                onBlur={commitClose}
                onKeyDown={(e) => {
                  if (e.key === "Enter") commitClose();
                  if (e.key === "Escape") {
                    setPendingClose(null);
                    setReasonDraft("");
                  }
                }}
                className="min-w-0 flex-1 rounded-md border border-shell-600/60 bg-shell-800 px-1.5 py-0.5 text-[11px] text-ink-300 placeholder:text-ink-700"
                title="Close reason (saved with the status change; Esc cancels)"
              />
              <button
                type="button"
                onClick={commitClose}
                className="rounded-md bg-brand-500 px-2 py-0.5 text-[11px] font-semibold text-shell-950 hover:bg-brand-400"
              >
                Close
              </button>
            </>
          )}
        </div>
      )}
      {error && <p className="mt-1.5 text-[11px] text-danger-300">{error}</p>}
    </div>
  );
}

/** The NEW REQUEST composer (top of the board). Submitting inserts an
 * optimistic card at the top of 'pending'; the server row replaces it on
 * 201, and a 409 (the 5-open cap) removes it and shows the reason. */
function Composer({
  onSubmit,
  busy,
  error,
  // C12a: the board focuses this input when the palette asks for it.
  titleRef,
}: {
  onSubmit: (title: string, body: string, kind: RequestKind) => void;
  busy: boolean;
  error: string;
  titleRef?: React.RefObject<HTMLInputElement | null>;
}) {
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [kind, setKind] = useState<RequestKind>("feature");
  return (
    <div className="rounded-lg border border-shell-600/40 bg-shell-850 p-3">
      <div className="flex flex-wrap items-center gap-2">
        <input
          ref={titleRef}
          type="text"
          value={title}
          maxLength={MAX_TITLE}
          placeholder={`What should we build or fix? (1–${MAX_TITLE})`}
          onChange={(e) => setTitle(e.target.value)}
          className="min-w-52 flex-1 rounded-md border border-shell-600/60 bg-shell-800 px-2.5 py-1.5 text-sm text-ink-100 placeholder:text-ink-700"
        />
        <select
          value={kind}
          onChange={(e) => setKind(e.target.value as RequestKind)}
          className="rounded-md border border-shell-600/60 bg-shell-800 px-2 py-1.5 text-xs text-ink-300"
          title="Kind"
        >
          {KINDS.map((k) => (
            <option key={k} value={k}>
              {k}
            </option>
          ))}
        </select>
        <button
          type="button"
          disabled={busy || title.trim().length === 0 || body.trim().length > MAX_BODY}
          onClick={() => {
            onSubmit(title.trim(), body.trim(), kind);
            setTitle("");
            setBody("");
            setKind("feature");
          }}
          className="flex items-center gap-1.5 rounded-md bg-brand-500 px-3 py-1.5 text-xs font-semibold text-shell-950 transition-colors hover:bg-brand-400 disabled:cursor-default disabled:opacity-50"
        >
          <SendIcon className="h-3.5 w-3.5" />
          File request
        </button>
      </div>
      <textarea
        value={body}
        onChange={(e) => setBody(e.target.value)}
        rows={2}
        placeholder="Details (optional)"
        className="mt-2 w-full resize-y rounded-md border border-shell-600/60 bg-shell-800 px-2.5 py-1.5 text-sm text-ink-100 placeholder:text-ink-700"
      />
      <div className="mt-1 flex items-center justify-between">
        <span className="text-[10px] text-danger-300">{error}</span>
        <span className={`text-[10px] tabular-nums ${body.length > MAX_BODY ? "text-danger-300" : "text-ink-700"}`}>
          {body.length}/{MAX_BODY}
        </span>
      </div>
    </div>
  );
}

export function RequestsBoard({
  focusId,
  onFocusConsumed,
  refreshKey,
  focusComposer,
}: {
  /** C8a: bell deep link — scroll to + highlight this card once. */
  focusId: string | null;
  /** Called once the focus has been consumed (the Shell clears it). */
  onFocusConsumed: () => void;
  /** C8a: bumped by the Shell on every `request_update` WS frame -> refetch. */
  refreshKey: number;
  /** C12a: palette "New feature request" nonce — opens the composer and
   * focuses its title input (0 = initial mount, not a real request). */
  focusComposer: number;
}) {
  const { user, api } = useAuth();
  const isAdmin = user?.role === "admin";
  const [items, setItems] = useState<RequestItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [statusFilter, setStatusFilter] = useState<"all" | RequestStatus>("all");
  const [kindFilter, setKindFilter] = useState<"all" | RequestKind>("all");
  const [composerOpen, setComposerOpen] = useState(false);
  const [composerBusy, setComposerBusy] = useState(false);
  const [composerError, setComposerError] = useState("");
  const [cardError, setCardError] = useState<Record<string, string>>({});
  // Assignee options (admin only) — the company directory.
  const [users, setUsers] = useState<DirectoryUser[]>([]);
  // C12a: the composer's title input (the palette focuses it on request).
  const composerTitleRef = useRef<HTMLInputElement | null>(null);

  const load = useCallback(async () => {
    try {
      // The board filters client-side, so one page (server cap 200) holds
      // the backlog for a single-company scope.
      const page = await api.listRequests({ limit: 200 });
      setItems(page.items);
      setLoadError(null);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : "Could not load requests.");
    } finally {
      setLoading(false);
    }
  }, [api]);

  // Initial load + any live `request_update` frame (refreshKey bump).
  useEffect(() => {
    void load();
  }, [load, refreshKey]);

  // Assignee directory, lazily, admin only.
  useEffect(() => {
    if (!isAdmin) return;
    let cancelled = false;
    api
      .users()
      .then((dir) => {
        if (!cancelled) setUsers(dir);
      })
      .catch(() => {
        // non-fatal: the assignee select stays unassigned-only
      });
    return () => {
      cancelled = true;
    };
  }, [isAdmin, api]);

  // C12a: the palette's "New feature request" — expand the composer and
  // focus the title input. A zero beat lets the input mount first (the
  // composer is collapsed until this runs); the nonce re-triggers repeats.
  useEffect(() => {
    if (!focusComposer || focusComposer <= 0) return;
    setComposerOpen(true);
    const t = window.setTimeout(() => composerTitleRef.current?.focus(), 0);
    return () => window.clearTimeout(t);
  }, [focusComposer]);

  // Bell deep link: scroll the card into view + highlight it briefly.
  useEffect(() => {
    if (!focusId || loading) return;
    const el = document.querySelector<HTMLElement>(`[data-request-id="${CSS.escape(focusId)}"]`);
    if (!el) {
      // The card isn't on the current page (older than the 200 cap): the
      // board already shows the backlog head — consume the link anyway.
      onFocusConsumed();
      return;
    }
    el.scrollIntoView({ behavior: "smooth", block: "center" });
    el.classList.add("ring-2", "ring-brand-400");
    const t = window.setTimeout(() => el.classList.remove("ring-2", "ring-brand-400"), 2500);
    onFocusConsumed();
    return () => window.clearTimeout(t);
  }, [focusId, loading, items, onFocusConsumed]);

  /** Optimistic upvote toggle; a failed PATCH restores the server truth. */
  const onVote = useCallback(
    async (r: RequestItem) => {
      const next = !r.viewer_voted;
      setItems((cur) =>
        cur.map((x) =>
          x.id === r.id ? { ...x, viewer_voted: next, vote_count: x.vote_count + (next ? 1 : -1) } : x,
        ),
      );
      try {
        const res = await api.toggleRequestVote(r.id);
        setItems((cur) =>
          cur.map((x) =>
            x.id === r.id ? { ...x, viewer_voted: res.voted, vote_count: res.vote_count } : x,
          ),
        );
      } catch {
        // Revert + restore: the refetch below heals the whole board.
        setItems((cur) => cur.map((x) => (x.id === r.id ? r : x)));
        void load();
      }
    },
    [api, load],
  );

  /** Admin: status transition. Optimistic; a 409 (terminal card) reverts
   * via the refetch and shows the server's reason inline. `closeReason` is
   * only ever set when moving INTO done/declined (one PATCH, see card). */
  const onTriageStatus = useCallback(
    async (r: RequestItem, status: RequestStatus, closeReason?: string | null) => {
      setCardError((m) => ({ ...m, [r.id]: "" }));
      setItems((cur) => cur.map((x) => (x.id === r.id ? { ...x, status } : x)));
      try {
        const updated = await api.triageRequest(r.id, {
          status,
          ...(closeReason !== undefined ? { close_reason: closeReason } : {}),
        });
        setItems((cur) => cur.map((x) => (x.id === r.id ? updated : x)));
      } catch (e) {
        setCardError((m) => ({ ...m, [r.id]: e instanceof ApiError ? e.message : "Triage failed." }));
        void load();
      }
    },
    [api, load],
  );

  /** Admin: assignee (idempotent same-status triage). */
  const onAssignee = useCallback(
    async (r: RequestItem, assigneeId: string) => {
      setCardError((m) => ({ ...m, [r.id]: "" }));
      try {
        const updated = await api.triageRequest(r.id, {
          status: r.status,
          assignee_id: assigneeId === "" ? null : assigneeId,
        });
        setItems((cur) => cur.map((x) => (x.id === r.id ? updated : x)));
      } catch (e) {
        setCardError((m) => ({ ...m, [r.id]: e instanceof ApiError ? e.message : "Could not update assignee." }));
        void load();
      }
    },
    [api, load],
  );

  /** Optimistic create: the card appears at the top of 'pending' instantly
   * and is replaced by the server row on 201. */
  const onSubmit = useCallback(
    async (title: string, body: string, kind: RequestKind) => {
      setComposerBusy(true);
      setComposerError("");
      const tempId = `tmp-${crypto.randomUUID()}`;
      const now = new Date().toISOString();
      const optimistic: RequestItem = {
        id: tempId,
        title,
        body,
        kind,
        status: "pending",
        assignee_id: null,
        assignee_name: null,
        requester_email: user?.email ?? null,
        created_at: now,
        updated_at: now,
        closed_at: null,
        close_reason: null,
        vote_count: 0,
        viewer_voted: false,
      };
      setItems((cur) => [optimistic, ...cur]);
      try {
        const created = await api.createRequest({ title, body: body || undefined, kind });
        setItems((cur) => cur.map((x) => (x.id === tempId ? created : x)));
      } catch (e) {
        // 409 at the open-request cap: show the server's message, drop the
        // optimistic card.
        setComposerError(e instanceof ApiError ? e.message : "Could not file the request.");
        setItems((cur) => cur.filter((x) => x.id !== tempId));
      } finally {
        setComposerBusy(false);
      }
    },
    [api, user?.email],
  );

  const visible = items.filter(
    (r) =>
      (statusFilter === "all" || r.status === statusFilter) &&
      (kindFilter === "all" || r.kind === kindFilter),
  );
  const openCount = items.filter((r) => r.status !== "done" && r.status !== "declined").length;

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* Filter chips: status (columns) + kind (cards inside them). */}
      <div className="flex shrink-0 flex-wrap items-center gap-1.5 border-b border-shell-600/30 px-4 py-2.5">
        <Chip active={statusFilter === "all"} onClick={() => setStatusFilter("all")}>
          All
        </Chip>
        {STATUSES.map((s) => (
          <Chip key={s} active={statusFilter === s} onClick={() => setStatusFilter(s)}>
            {STATUS_LABEL[s]}
          </Chip>
        ))}
        <span className="mx-1 h-4 w-px shrink-0 bg-shell-600/50" aria-hidden="true" />
        <Chip active={kindFilter === "all"} onClick={() => setKindFilter("all")}>
          all kinds
        </Chip>
        {KINDS.map((k) => (
          <Chip key={k} active={kindFilter === k} onClick={() => setKindFilter(k)}>
            {k}
          </Chip>
        ))}
        <span className="ml-auto shrink-0 text-[11px] text-ink-700 tabular-nums">
          {openCount} open / {items.length} total
        </span>
      </div>

      {/* Composer (collapsed by default — the board is the surface, the
       * form is one click away). */}
      <div className="shrink-0 px-4 pt-3">
        {composerOpen ? (
          <Composer
            onSubmit={(t, b, k) => void onSubmit(t, b, k)}
            busy={composerBusy}
            error={composerError}
            titleRef={composerTitleRef}
          />
        ) : (
          <button
            type="button"
            onClick={() => setComposerOpen(true)}
            className="mb-2 flex items-center gap-1.5 rounded-md border border-dashed border-shell-600/60 px-3 py-1.5 text-xs font-medium text-ink-500 transition-colors hover:border-brand-500/40 hover:text-brand-300"
          >
            <LightbulbIcon className="h-3.5 w-3.5" />
            New request
          </button>
        )}
      </div>

      {/* The board: one column per status (horizontally scrollable on
       * narrow screens; fixed card width keeps columns readable). */}
      <div className="min-h-0 flex-1 overflow-x-auto overflow-y-hidden p-4">
        <div className="flex h-full gap-3">
          {(statusFilter === "all" ? STATUSES : [statusFilter]).map((s) => {
            const col = visible.filter((r) => r.status === s);
            return (
              <section key={s} className="flex h-full w-72 shrink-0 flex-col" aria-label={STATUS_LABEL[s]}>
                <header className="flex shrink-0 items-center justify-between px-1 pb-2">
                  <span className="text-[11px] font-semibold tracking-wider text-ink-500 uppercase">
                    {STATUS_LABEL[s]}
                  </span>
                  <span className="text-[11px] text-ink-700 tabular-nums">{col.length}</span>
                </header>
                <div className="min-h-0 flex-1 space-y-2 overflow-y-auto pr-1">
                  {loading && col.length === 0 && <p className="px-1 text-xs text-ink-700">Loading…</p>}
                  {!loading && col.length === 0 && (
                    <p className="px-1 text-xs text-ink-700/70">—</p>
                  )}
                  {col.map((r) => (
                    <RequestCard
                      key={r.id}
                      r={r}
                      users={users}
                      isAdmin={isAdmin}
                      onVote={(x) => void onVote(x)}
                      onTriageStatus={(x, st, reason) => void onTriageStatus(x, st, reason)}
                      onAssignee={(x, uid) => void onAssignee(x, uid)}
                      error={cardError[r.id] ?? ""}
                    />
                  ))}
                </div>
              </section>
            );
          })}
        </div>
      </div>
      {loadError && (
        <div className="shrink-0 border-t border-danger-400/20 bg-danger-400/10 px-4 py-2 text-xs text-danger-300">
          {loadError}
        </div>
      )}
    </div>
  );
}
