import type { Channel } from "../types";
import type { WsPhase } from "../ws/client";
import { Avatar } from "./Avatar";

export function TopBar({
  channel,
  wsPhase,
  presence,
}: {
  channel: Channel;
  wsPhase: WsPhase;
  /** C4: users connected right now on this channel (live presence). */
  presence?: ReadonlyArray<{ id: string; name: string }>;
}) {
  const live = wsPhase === "open" || wsPhase === "resuming";
  const online = presence ?? [];
  const shown = online.slice(0, 3);
  const overflow = online.length - shown.length;
  return (
    <header className="flex h-14 shrink-0 items-center gap-3 border-b border-shell-600/30 bg-shell-900 px-4">
      <div className="min-w-0">
        <h1 className="truncate text-[15px] font-semibold tracking-wide text-ink-100">
          <span className="text-brand-300">#</span> {channel.name}
        </h1>
        {channel.topic && <p className="truncate text-xs text-ink-700">{channel.topic}</p>}
      </div>
      <span
        className={`ml-auto flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-medium tracking-wide ${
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
    </header>
  );
}
