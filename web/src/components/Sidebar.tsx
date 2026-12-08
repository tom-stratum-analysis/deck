import type { Channel } from "../types";
import { useAuth } from "../auth";
import { Avatar } from "./Avatar";
import { BookmarkIcon, LightbulbIcon, LogoMark, LogoutIcon, ShieldIcon } from "./icons";

/** C6/C8a/C8b: the main panes the Sidebar can switch to. */
export type MainView = "channels" | "admin" | "requests" | "saved";

/** C12a: exported so the global Alt+1..9 handler (Shell) indexes the SAME
 * ordered list the sidebar renders. 'general' pinned first, other
 * company-wide channels next, then team channels — alphabetical within
 * each group. */
export function sortChannels(channels: Channel[]): Channel[] {
  // 'general' pinned first, other company-wide channels next, then team
  // channels — alphabetical within each group.
  const rank = (c: Channel) => (c.name === "general" ? 0 : c.team_id === null ? 1 : 2);
  return [...channels].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}

export function Sidebar({
  channels,
  loading,
  activeId,
  onSelect,
  unread,
  isAdmin,
  view,
  onView,
}: {
  channels: Channel[];
  loading: boolean;
  activeId: string | null;
  onSelect: (id: string) => void;
  /** C4: per-channel unread counts (channel id -> n); 0/absent = clean. */
  unread?: ReadonlyMap<string, number>;
  /** C6: show the Admin rail item (role === 'admin'). */
  isAdmin?: boolean;
  /** C6/C8a: which main view is active. */
  view?: MainView;
  /** C6/C8a: switch the main view. */
  onView?: (v: MainView) => void;
}) {
  const { user, logout } = useAuth();

  return (
    <aside className="flex w-64 shrink-0 flex-col border-r border-shell-600/30 bg-shell-850">
      <div className="flex items-center gap-2.5 px-4 pb-3 pt-4">
        <LogoMark className="h-7 w-7 text-brand-400" />
        <span className="text-[15px] font-semibold tracking-widest text-ink-100 uppercase">Deck</span>
      </div>

      <nav className="flex-1 overflow-y-auto px-2 pb-2">
        <p className="px-2 pb-1 pt-2 text-[11px] font-semibold tracking-wider text-ink-700 uppercase">
          Channels
        </p>
        {loading && <p className="px-2 py-1 text-xs text-ink-700">Loading…</p>}
        {!loading && channels.length === 0 && (
          <p className="px-2 py-1 text-xs text-ink-700">No channels yet.</p>
        )}
        {sortChannels(channels).map((c) => {
          const active = c.id === activeId;
          // C4: unread badge = min(count, 99)+"+"; the open channel's badge
          // clears within one mark-read flush (~300 ms).
          const n = unread?.get(c.id) ?? 0;
          return (
            <button
              key={c.id}
              type="button"
              onClick={() => onSelect(c.id)}
              className={`group flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors ${
                active
                  ? "bg-shell-700/70 text-ink-100"
                  : n > 0
                    ? "font-semibold text-ink-300 hover:bg-shell-750 hover:text-ink-100"
                    : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
              }`}
            >
              <span
                className={`w-3.5 text-center ${active ? "text-brand-300" : "text-ink-700 group-hover:text-ink-500"}`}
              >
                #
              </span>
              <span className="min-w-0 flex-1 truncate font-medium">{c.name}</span>
              {c.team_id === null && (
                <span className="shrink-0 rounded-sm border border-shell-600/50 px-1 py-px text-[9px] tracking-wider text-ink-700 uppercase">
                  company
                </span>
              )}
              {n > 0 && (
                <span className="ml-1 shrink-0 rounded-full bg-brand-500/80 px-1.5 py-px text-[10px] font-bold leading-4 text-shell-950 tabular-nums">
                  {Math.min(n, 99) === 99 && n > 99 ? "99+" : String(Math.min(n, 99))}
                </span>
              )}
            </button>
          );
        })}
      </nav>
      {/* C8a: the Workspace rail is for everyone now — Requests is a
       * company-wide surface (any member can file/upvote), Admin stays
       * admin-only. */}
      <nav className="border-t border-shell-600/30 px-2 pt-3">
        <p className="px-2 pb-1 text-[11px] font-semibold tracking-wider text-ink-700 uppercase">
          Workspace
        </p>
        <button
          type="button"
          onClick={() => onView?.(view === "requests" ? "channels" : "requests")}
          title="Feature & bug requests"
          className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors ${
            view === "requests"
              ? "bg-shell-700/70 text-ink-100"
              : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
          }`}
        >
          <LightbulbIcon
            className={`h-3.5 w-3.5 ${view === "requests" ? "text-brand-300" : "text-ink-700"}`}
          />
          <span className="font-medium">Requests</span>
        </button>
        {/* C8b: Saved is personal (per-user bookmarks) — visible to everyone. */}
        <button
          type="button"
          onClick={() => onView?.(view === "saved" ? "channels" : "saved")}
          title="Your saved messages"
          className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors ${
            view === "saved"
              ? "bg-shell-700/70 text-ink-100"
              : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
          }`}
        >
          <BookmarkIcon
            filled={view === "saved"}
            className={`h-3.5 w-3.5 ${view === "saved" ? "text-brand-300" : "text-ink-700"}`}
          />
          <span className="font-medium">Saved</span>
        </button>
        {isAdmin && (
          <button
            type="button"
            onClick={() => onView?.(view === "admin" ? "channels" : "admin")}
            className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors ${
              view === "admin"
                ? "bg-shell-700/70 text-ink-100"
                : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
            }`}
          >
            <ShieldIcon className={`h-3.5 w-3.5 ${view === "admin" ? "text-brand-300" : "text-ink-700"}`} />
            <span className="font-medium">Admin</span>
          </button>
        )}
      </nav>

      <div className="flex items-center gap-2.5 border-t border-shell-600/30 px-3 py-3">
        {user && <Avatar id={user.id} name={user.display_name} size="sm" />}
        <div className="min-w-0 flex-1">
          <p className="truncate text-xs font-medium text-ink-300">{user?.display_name ?? ""}</p>
          <p className="truncate text-[10px] text-ink-700">{user?.email ?? ""}</p>
        </div>
        <button
          type="button"
          onClick={() => void logout()}
          title="Sign out"
          className="rounded-md p-1.5 text-ink-700 transition-colors hover:bg-shell-750 hover:text-ink-300"
        >
          <LogoutIcon className="h-4 w-4" />
        </button>
      </div>
    </aside>
  );
}
