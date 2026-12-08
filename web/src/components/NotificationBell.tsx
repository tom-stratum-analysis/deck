import type { NotificationItem } from "../types";
import { timeAgo } from "../util";
import { BellIcon, CloseIcon } from "./icons";

/**
 * C6: bell + unread badge + dropdown panel. The parent (Shell) owns the
 * notification state (seeded from GET /me/notifications, then patched by
 * user-lane WS events) — this component is pure presentation + intents.
 */
export function NotificationBell({
  items,
  unread,
  open,
  onToggle,
  onOpenItem,
  onMarkAllRead,
}: {
  items: NotificationItem[];
  unread: number;
  open: boolean;
  onToggle: () => void;
  onOpenItem: (n: NotificationItem) => void;
  onMarkAllRead: () => void;
}) {
  return (
    <div className="relative">
      <button
        type="button"
        onClick={onToggle}
        title="Notifications"
        className={`relative rounded-md p-2 transition-colors ${
          open ? "bg-shell-750 text-ink-100" : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
        }`}
      >
        <BellIcon className="h-5 w-5" />
        {unread > 0 && (
          <span className="absolute -top-0.5 -right-0.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-brand-500 px-1 text-[9px] font-bold leading-none text-shell-950 tabular-nums">
            {unread > 99 ? "99+" : String(unread)}
          </span>
        )}
      </button>
      {open && (
        <>
          {/* Click-outside catcher (sibling of the panel, transparent). */}
          <div className="fixed inset-0 z-20" onClick={onToggle} aria-hidden="true" />
          <div className="absolute top-full right-0 z-30 mt-1 flex max-h-[420px] w-[360px] flex-col overflow-hidden rounded-xl border border-shell-600/50 bg-shell-850 shadow-2xl">
            <div className="flex shrink-0 items-center justify-between border-b border-shell-600/40 px-3 py-2">
              <span className="text-xs font-semibold tracking-wider text-ink-300 uppercase">
                Notifications
              </span>
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={onMarkAllRead}
                  disabled={unread === 0}
                  className="rounded-md px-2 py-1 text-[11px] text-brand-300 transition-colors hover:bg-shell-750 disabled:cursor-default disabled:text-ink-700"
                >
                  Mark all read
                </button>
                <button
                  type="button"
                  onClick={onToggle}
                  className="rounded-md p-1 text-ink-700 hover:bg-shell-750 hover:text-ink-300"
                >
                  <CloseIcon className="h-3.5 w-3.5" />
                </button>
              </div>
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto">
              {items.length === 0 && (
                <p className="px-4 py-8 text-center text-xs text-ink-700">
                  You are all caught up.
                </p>
              )}
              {items.map((n) => (
                <button
                  key={n.id}
                  type="button"
                  onClick={() => onOpenItem(n)}
                  className={`flex w-full items-start gap-2.5 border-b border-shell-600/20 px-3 py-2.5 text-left transition-colors hover:bg-shell-750 ${
                    n.read_at === null ? "bg-shell-800/70" : ""
                  }`}
                >
                  <span
                    className={`mt-1.5 h-2 w-2 shrink-0 rounded-full ${
                      n.read_at === null ? "bg-brand-400" : "bg-transparent"
                    }`}
                    aria-hidden="true"
                  />
                  <span className="min-w-0 flex-1">
                    <span className="flex items-baseline gap-1.5">
                      <span className="text-xs font-semibold text-ink-300">
                        {n.sender_display_name}
                      </span>
                      <span className="truncate text-[11px] text-ink-700">
                        in <span className="text-brand-300">#{n.channel_name}</span>
                      </span>
                    </span>
                    <span className="mt-0.5 block truncate text-xs text-ink-500">{n.preview}</span>
                  </span>
                  <span className="shrink-0 text-[10px] text-ink-700 tabular-nums">
                    {timeAgo(n.created_at)}
                  </span>
                </button>
              ))}
            </div>
          </div>
        </>
      )}
    </div>
  );
}
