import type { Channel } from "../types";
import type { WsPhase } from "../ws/client";

export function TopBar({ channel, wsPhase }: { channel: Channel; wsPhase: WsPhase }) {
  const live = wsPhase === "open" || wsPhase === "resuming";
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
    </header>
  );
}
