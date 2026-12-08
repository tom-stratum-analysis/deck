import { useEffect, useRef, useState, type ReactNode } from "react";
import type { Channel, NotifyLevel } from "../types";
import { useAuth } from "../auth";
import type { WsPhase } from "../ws/client";
import { Avatar } from "./Avatar";
import { ChevronIcon, DownloadIcon, GearIcon, MicIcon } from "./icons";
import { HuddleModal } from "./HuddleModal";

const LEVELS: { value: NotifyLevel; label: string }[] = [
  { value: "always", label: "Always notify" },
  { value: "mentions", label: "Only @mentions" },
  { value: "never", label: "Mute" },
];

export function TopBar({
  channel,
  wsPhase,
  presence,
  bell,
  onOpenSettings,
  onLeft,
  huddleEnabled,
  onOpenPalette,
  onHuddleToggle,
}: {
  channel: Channel;
  wsPhase: WsPhase;
  /** C4: users connected right now on this channel (live presence). */
  presence?: ReadonlyArray<{ id: string; name: string }>;
  /** C6: notification bell + panel (rendered by the Shell). */
  bell?: ReactNode;
  /** C6: open the personal settings modal. */
  onOpenSettings: () => void;
  /** C6: the user left this channel (the Shell drops it from the list). */
  onLeft?: (channelId: string) => void;
  /** C11: voice huddles configured on the server (boot probe) — the mic
   * button is hidden entirely when false. */
  huddleEnabled: boolean;
  /** C12a: open the command palette (the 'Ctrl K' chip + its click target). */
  onOpenPalette: () => void;
  /** C12a: report huddle modal open/close to the Shell, so the global key
   * handler knows an overlay owns the keyboard. */
  onHuddleToggle?: (open: boolean) => void;
}) {
  const { api } = useAuth();
  const [menuOpen, setMenuOpen] = useState(false);
  const [level, setLevel] = useState<NotifyLevel | null>(null);
  const [busy, setBusy] = useState(false);
  // C11: the huddle modal is open for THIS channel (the modal is keyed by
  // channel.id below, so a channel switch tears the old room down).
  const [huddleOpen, setHuddleOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);

  // The TopBar is remounted per channel (keyed in the Shell), so a fetch on
  // first open is the whole lifecycle.
  useEffect(() => {
    if (!menuOpen) return;
    api
      .getChannelNotify(channel.id)
      .then(setLevel)
      .catch(() => setLevel(null));
  }, [menuOpen, api, channel.id]);

  // Close on outside click.
  useEffect(() => {
    if (!menuOpen) return;
    const onDoc = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) setMenuOpen(false);
    };
    document.addEventListener("mousedown", onDoc);
    return () => document.removeEventListener("mousedown", onDoc);
  }, [menuOpen]);

  const setLevelSafe = async (l: NotifyLevel) => {
    setBusy(true);
    try {
      await api.setChannelNotify(channel.id, l);
      setLevel(l);
    } catch {
      // transient: the menu closes anyway; the user can retry
    } finally {
      setBusy(false);
      setMenuOpen(false);
    }
  };

  const leave = async () => {
    setMenuOpen(false);
    setBusy(true);
    try {
      await api.leaveChannel(channel.id);
      onLeft?.(channel.id);
    } catch {
      // a transient failure just stays put
    } finally {
      setBusy(false);
    }
  };

  // C8b: export the channel's full history — fetch the attachment as a
  // Blob and hand it to a download link. The filename mirrors the
  // server's Content-Disposition ({channel}.{json|md}); channel names are
  // slug-safe by construction (server-side name validation).
  const exportChannel = async (format: "json" | "markdown") => {
    setMenuOpen(false);
    setBusy(true);
    try {
      const blob = await api.channelExport(channel.id, format);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${channel.name}.${format === "json" ? "json" : "md"}`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch {
      // transient: the user can re-open the menu and retry
    } finally {
      setBusy(false);
    }
  };

  const live = wsPhase === "open" || wsPhase === "resuming";
  const online = presence ?? [];
  const shown = online.slice(0, 3);
  const overflow = online.length - shown.length;
  return (
    <header className="flex h-14 shrink-0 items-center gap-3 border-b border-shell-600/30 bg-shell-900 px-4">
      <div className="relative min-w-0" ref={menuRef}>
        <button
          type="button"
          onClick={() => setMenuOpen((o) => !o)}
          className="-mx-1.5 flex min-w-0 items-center gap-1.5 rounded-md px-1.5 py-1 hover:bg-shell-750"
          title="Channel settings"
        >
          <h1 className="truncate text-[15px] font-semibold tracking-wide text-ink-100">
            <span className="text-brand-300">#</span> {channel.name}
          </h1>
          <ChevronIcon
            className={`h-3.5 w-3.5 shrink-0 text-ink-700 transition-transform ${
              menuOpen ? "rotate-180" : ""
            }`}
          />
        </button>
        {channel.topic && !menuOpen && (
          <p className="truncate pl-1.5 text-xs text-ink-700">{channel.topic}</p>
        )}
        {menuOpen && (
          <div className="absolute top-full left-0 z-30 mt-1 w-60 rounded-xl border border-shell-600/50 bg-shell-850 p-1.5 shadow-2xl">
            <p className="px-2 pb-1 pt-1 text-[10px] font-semibold tracking-wider text-ink-700 uppercase">
              Notifications
            </p>
            {LEVELS.map((l) => (
              <button
                key={l.value}
                type="button"
                disabled={busy}
                onClick={() => void setLevelSafe(l.value)}
                className={`flex w-full items-center justify-between rounded-md px-2 py-1.5 text-left text-xs transition-colors hover:bg-shell-750 disabled:opacity-50 ${
                  level === l.value ? "text-brand-300" : "text-ink-300"
                }`}
              >
                {l.label}
                {level === l.value && <span className="text-[10px]">✓</span>}
              </button>
            ))}
            {/* C8b: full-history export (member-gated server-side). */}
            <div className="mx-1 my-1.5 border-t border-shell-600/40" />
            <p className="px-2 pb-1 pt-1 text-[10px] font-semibold tracking-wider text-ink-700 uppercase">
              Export
            </p>
            <button
              type="button"
              disabled={busy}
              onClick={() => void exportChannel("json")}
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-ink-300 transition-colors hover:bg-shell-750 disabled:opacity-50"
            >
              <DownloadIcon className="h-3.5 w-3.5 text-ink-700" />
              Export as JSON
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void exportChannel("markdown")}
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-ink-300 transition-colors hover:bg-shell-750 disabled:opacity-50"
            >
              <DownloadIcon className="h-3.5 w-3.5 text-ink-700" />
              Export as Markdown
            </button>
            {channel.team_id !== null && (
              <>
                <div className="mx-1 my-1.5 border-t border-shell-600/40" />
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void leave()}
                  className="w-full rounded-md px-2 py-1.5 text-left text-xs text-danger-300 transition-colors hover:bg-shell-750 disabled:opacity-50"
                >
                  Leave #{channel.name}
                </button>
              </>
            )}
          </div>
        )}
      </div>
      <div className="ml-auto flex shrink-0 items-center gap-2.5">
        {/* C12a: command-palette hint chip — desktop only (hidden below the
         * md breakpoint, 768px); also a click target. */}
        <button
          type="button"
          onClick={onOpenPalette}
          title="Command palette"
          className="hidden items-center gap-1 rounded-md border border-shell-600/50 bg-shell-800 px-2 py-1 transition-colors hover:border-shell-500 md:flex"
        >
          <span className="text-[10px] font-medium text-ink-700">Ctrl</span>
          <span className="text-[10px] font-semibold text-ink-300">K</span>
        </button>
        <span
          className={`flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-medium tracking-wide ${
            live
              ? "border-brand-500/30 bg-brand-900/40 text-brand-300"
              : "border-warn-400/30 bg-warn-400/10 text-warn-300"
          }`}
          title={live ? "Connected to the realtime gateway" : "Reconnecting to the gateway"}
        >
          <span className={`h-1.5 w-1.5 rounded-full ${live ? "bg-brand-400" : "animate-pulse bg-warn-400"}`} />
          {live ? "live" : "reconnecting"}
        </span>
        {/* C4: connected users — stacked avatars (max 3 + overflow) with count. */}
        {online.length > 0 && (
          <div
            className="flex shrink-0 items-center gap-1.5"
            title={`${online.length} online: ${online.map((u) => u.name).join(", ")}`}
          >
            <div className="flex -space-x-1.5">
              {shown.map((u) => (
                <span key={u.id} className="rounded-full ring-2 ring-shell-900">
                  <Avatar id={u.id} name={u.name} size="sm" />
                </span>
              ))}
            </div>
            <span className="text-[11px] text-ink-500 tabular-nums">
              {online.length > 3 ? `${online.length}` : ""}
              {online.length > 3 && overflow > 0 ? ` (+${overflow} more)` : ""}
            </span>
          </div>
        )}
        {/* C11: voice huddle — audio only, one per channel. Hidden when
         * the server has no LiveKit configured (the App boot probe). */}
        {huddleEnabled && (
          <button
            type="button"
            onClick={() => {
              setHuddleOpen(true);
              onHuddleToggle?.(true);
            }}
            title={huddleOpen ? "Huddle in progress" : "Start a voice huddle (audio only)"}
            className={`rounded-md p-2 transition-colors ${
              huddleOpen
                ? "bg-brand-900/40 text-brand-300"
                : "text-ink-500 hover:bg-shell-750 hover:text-ink-300"
            }`}
          >
            <MicIcon className="h-5 w-5" />
          </button>
        )}
        {/* C6: notification bell (badge + panel) and personal settings. */}
        {bell}
        <button
          type="button"
          onClick={onOpenSettings}
          title="Settings"
          className="rounded-md p-2 text-ink-500 transition-colors hover:bg-shell-750 hover:text-ink-300"
        >
          <GearIcon className="h-5 w-5" />
        </button>
      </div>
      {huddleOpen && (
        <HuddleModal
          key={channel.id}
          channelId={channel.id}
          channelName={channel.name}
          onClose={() => {
            setHuddleOpen(false);
            onHuddleToggle?.(false);
          }}
        />
      )}
    </header>
  );
}
