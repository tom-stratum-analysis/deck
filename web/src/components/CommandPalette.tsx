import { Fragment, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { rank } from "../keyboard";
import type { Channel } from "../types";
import type { MainView } from "./Sidebar";
import {
  BookmarkIcon,
  GearIcon,
  LightbulbIcon,
  LogoutIcon,
  MoonIcon,
  SearchIcon,
  ShieldIcon,
} from "./icons";

type PaletteGroup = "channels" | "views" | "actions";

interface PaletteItem {
  id: string;
  group: PaletteGroup;
  label: string;
  icon: ReactNode;
  run: () => void;
}

/** Group render order: channels first, then views, then actions. */
const GROUP_ORDER: Record<PaletteGroup, number> = { channels: 0, views: 1, actions: 2 };
const GROUP_LABEL: Record<PaletteGroup, string> = {
  channels: "Channels",
  views: "Views",
  actions: "Actions",
};

/**
 * C12a: the Ctrl+K command palette.
 *
 * Items are built ONLY from state the Shell already holds (channel list,
 * role, DND override) — no new endpoints. Ranking is the pure `rank()`
 * from keyboard.ts; ties break by group order, then alphabetically.
 *
 * Channel items navigate with a plain channel select: the spec's
 * "channel view + ?focus=none" intent is "land at the default position
 * with no jump", and a literal ?focus=none would make the C6 focus
 * machinery page backwards hunting for a message id called "none"
 * (ChannelView treats the param as a message id).
 *
 * a11y: role=dialog + aria-modal; the list is a real listbox with
 * aria-activedescendant on the combobox input.
 *
 * Focus: the input is focused on mount (the Shell renders this component
 * only while open) and focus is returned to the previously focused element
 * on unmount; Tab/Shift+Tab are trapped (the input is the only focusable
 * control in the dialog).
 */
export function CommandPalette({
  channels,
  isAdmin,
  dndOn,
  onClose,
  onGotoChannel,
  onGotoView,
  onNewRequest,
  onOpenSettings,
  onToggleDnd,
  onLogout,
}: {
  channels: Channel[];
  /** The Admin view item is listed only for admins (role === 'admin'). */
  isAdmin: boolean;
  /** true = DND on, false = off, null = not fetched yet (neutral label). */
  dndOn: boolean | null;
  onClose: () => void;
  onGotoChannel: (id: string) => void;
  onGotoView: (v: MainView) => void;
  onNewRequest: () => void;
  onOpenSettings: () => void;
  onToggleDnd: () => void;
  onLogout: () => void;
}) {
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  /** The element that had focus before the palette opened (restored on close). */
  const restoreRef = useRef<HTMLElement | null>(null);

  // All items — derived from existing state, no new data. The DND label
  // reflects the current manual override (the Shell fetches it on open).
  const all = useMemo<PaletteItem[]>(() => {
    const dndLabel =
      dndOn === true
        ? "Turn off do-not-disturb"
        : dndOn === false
          ? "Turn on do-not-disturb (1 hour)"
          : "Toggle do-not-disturb";
    return [
      ...channels.map(
        (c): PaletteItem => ({
          id: `channel:${c.id}`,
          group: "channels",
          label: c.name,
          icon: <span className="w-4 text-center font-medium text-ink-700">#</span>,
          run: () => onGotoChannel(c.id),
        }),
      ),
      {
        id: "view:requests",
        group: "views",
        label: "Requests view",
        icon: <LightbulbIcon className="h-4 w-4 text-ink-700" />,
        run: () => onGotoView("requests"),
      },
      {
        id: "view:saved",
        group: "views",
        label: "Saved view",
        icon: <BookmarkIcon className="h-4 w-4 text-ink-700" />,
        run: () => onGotoView("saved"),
      },
      ...(isAdmin
        ? [
            {
              id: "view:admin",
              group: "views" as const,
              label: "Admin view",
              icon: <ShieldIcon className="h-4 w-4 text-ink-700" />,
              run: () => onGotoView("admin" as const),
            },
          ]
        : []),
      {
        id: "action:new-request",
        group: "actions",
        label: "New feature request",
        icon: <LightbulbIcon className="h-4 w-4 text-ink-700" />,
        run: onNewRequest,
      },
      {
        id: "action:settings",
        group: "actions",
        label: "Open settings",
        icon: <GearIcon className="h-4 w-4 text-ink-700" />,
        run: onOpenSettings,
      },
      {
        id: "action:dnd",
        group: "actions",
        label: dndLabel,
        icon: <MoonIcon className="h-4 w-4 text-ink-700" />,
        run: onToggleDnd,
      },
      {
        id: "action:logout",
        group: "actions",
        label: "Log out",
        icon: <LogoutIcon className="h-4 w-4 text-ink-700" />,
        run: onLogout,
      },
    ];
  }, [channels, isAdmin, dndOn, onGotoChannel, onGotoView, onNewRequest, onOpenSettings, onToggleDnd, onLogout]);

  // Filter + rank + tie-break (score desc, then group order, then alpha).
  const visible = useMemo(() => {
    return all
      .map((item) => ({ item, score: rank(query, item.label) }))
      .filter((x) => x.score > 0)
      .sort(
        (a, b) =>
          b.score - a.score ||
          GROUP_ORDER[a.item.group] - GROUP_ORDER[b.item.group] ||
          a.item.label.localeCompare(b.item.label),
      )
      .map((x) => x.item);
  }, [all, query]);

  // The result set changes on every keystroke: the highlight goes back to
  // the top, and the cursor is clamped if the list shrank under it.
  useEffect(() => {
    setActive(0);
  }, [query]);
  useEffect(() => {
    setActive((a) => Math.min(a, Math.max(0, visible.length - 1)));
  }, [visible.length]);

  // Focus in on mount, focus out on unmount (restore the previous owner).
  useEffect(() => {
    restoreRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus();
    return () => restoreRef.current?.focus();
  }, []);

  // Keep the active row in view (the list is scrollable).
  useEffect(() => {
    const el = listRef.current?.querySelector<HTMLElement>(`[data-idx="${active}"]`);
    el?.scrollIntoView({ block: "nearest" });
  }, [active, visible.length]);

  const runItem = (item: PaletteItem | undefined) => {
    if (!item) return;
    onClose();
    item.run();
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      // stopPropagation keeps the Shell's global handler (also listening on
      // window) from seeing this Escape — the palette owns it.
      e.stopPropagation();
      onClose();
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      // Wrap-around: no dead ends at either edge.
      setActive((a) => (visible.length === 0 ? 0 : (a + 1) % visible.length));
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      setActive((a) => (visible.length === 0 ? 0 : (a - 1 + visible.length) % visible.length));
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      runItem(visible[active]);
      return;
    }
    // Digits 1-9 quick-pick visible rows — ONLY while the input is empty:
    // with a query in the box a digit belongs to the search text, not to
    // row selection.
    if (query === "" && e.key >= "1" && e.key <= "9") {
      const i = Number(e.key) - 1;
      if (i < visible.length) {
        e.preventDefault();
        runItem(visible[i]);
        return;
      }
    }
    // Focus trap: Tab/Shift+Tab stay on the input (the dialog's only
    // focusable control) so the platform dialog cannot be escaped into.
    if (e.key === "Tab") {
      e.preventDefault();
      inputRef.current?.focus();
    }
  };

  return createPortal(
    <div className="fixed inset-0 z-[60] flex items-start justify-center px-4 pt-[12vh]">
      {/* Backdrop (120 ms fade) behind the panel; a click on it closes. */}
      <div
        className="deck-backdrop absolute inset-0 bg-shell-950/70"
        aria-hidden="true"
        onClick={onClose}
      />
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Command palette"
        onKeyDown={onKeyDown}
        className="deck-panel-in relative flex max-h-[70vh] w-full max-w-lg flex-col overflow-hidden rounded-xl border border-shell-600/60 bg-shell-900 shadow-2xl"
      >
        <div className="flex shrink-0 items-center gap-2.5 border-b border-shell-600/30 px-3.5 py-3">
          <SearchIcon className="h-4.5 w-4.5 shrink-0 text-ink-700" />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Jump to a channel, view, or action…"
            role="combobox"
            aria-expanded="true"
            aria-controls="deck-palette-list"
            aria-activedescendant={visible[active] ? `deck-opt-${visible[active].id}` : undefined}
            aria-label="Search commands"
            className="min-w-0 flex-1 bg-transparent text-sm text-ink-100 outline-none placeholder:text-ink-700"
          />
        </div>
        <div
          ref={listRef}
          id="deck-palette-list"
          role="listbox"
          aria-label="Commands"
          className="min-h-0 flex-1 overflow-y-auto p-1.5"
        >
          {visible.length === 0 && (
            <p className="px-3 py-8 text-center text-xs text-ink-700">
              No matches for “{query}”.
            </p>
          )}
          {visible.map((item, i) => (
            <Fragment key={item.id}>
              {(i === 0 || visible[i - 1].group !== item.group) && (
                <p className="px-2.5 pb-1 pt-2 text-[10px] font-semibold tracking-wider text-ink-700 uppercase">
                  {GROUP_LABEL[item.group]}
                </p>
              )}
              <button
                id={`deck-opt-${item.id}`}
                type="button"
                role="option"
                aria-selected={i === active}
                data-idx={i}
                onMouseEnter={() => setActive(i)}
                onClick={() => runItem(item)}
                className={`flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm transition-colors ${
                  i === active ? "bg-shell-750 text-ink-100" : "text-ink-300"
                }`}
              >
                <span className="flex h-4 w-4 shrink-0 items-center justify-center">{item.icon}</span>
                <span className="min-w-0 flex-1 truncate">{item.label}</span>
                {i < 9 && (
                  <kbd className="shrink-0 rounded border border-shell-600/60 bg-shell-800 px-1 text-[10px] font-medium text-ink-700">
                    {i + 1}
                  </kbd>
                )}
              </button>
            </Fragment>
          ))}
        </div>
        <div className="flex shrink-0 items-center gap-3 border-t border-shell-600/30 px-3.5 py-2 text-[10px] text-ink-700">
          <span>↑↓ navigate</span>
          <span>↵ select</span>
          <span>1–9 quick pick</span>
          <span className="ml-auto">esc close</span>
        </div>
      </div>
    </div>,
    document.body,
  );
}
