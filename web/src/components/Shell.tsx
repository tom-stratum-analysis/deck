import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type { Channel, DirectoryUser, WsFrame } from "../types";
import { DeckSocket, type WsPhase } from "../ws/client";
import { ChannelView } from "./ChannelView";
import { Sidebar } from "./Sidebar";
import { TopBar } from "./TopBar";

/** Live-frame + gap handler registered per open channel by ChannelView. */
export interface ChannelHandler {
  onMessage: (env: WsFrame) => void;
  onGap: (lastSeq: number) => void;
}

export function Shell() {
  const { user, api, getAccessToken } = useAuth();
  const [channels, setChannels] = useState<Channel[]>([]);
  const [channelsLoading, setChannelsLoading] = useState(true);
  const [channelsError, setChannelsError] = useState<string | null>(null);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [names, setNames] = useState<ReadonlyMap<string, string>>(new Map());
  const [wsPhase, setWsPhase] = useState<WsPhase>("connecting");
  const [rateLimited, setRateLimited] = useState(false);

  const socketRef = useRef<DeckSocket | null>(null);
  const handlersRef = useRef<Map<string, ChannelHandler>>(new Map());
  /** channelId -> newest seq seen; drives WS resume on (re)connect. */
  const cursorsRef = useRef<Map<string, number>>(new Map());

  // Channel list + user directory, once per session.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [chs, dir] = await Promise.all([api.channels(), api.users()]);
        if (cancelled) return;
        setChannels(chs);
        setNames(new Map(dir.map((d: DirectoryUser) => [d.id, d.display_name] as [string, string])));
        // Start on 'general' if the server seeded it, else the first one.
        const first = chs.find((c) => c.name === "general") ?? chs[0];
        setActiveId((prev) => prev ?? (first ? first.id : null));
      } catch (e) {
        if (!cancelled) {
          setChannelsError(e instanceof ApiError ? e.message : "Could not load channels.");
        }
      } finally {
        if (!cancelled) setChannelsLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [api]);

  // One live socket per session.
  useEffect(() => {
    if (!user) return;
    const sock = new DeckSocket({
      getAccessToken,
      getCursors: () =>
        [...cursorsRef.current.entries()].map(([channelId, lastSeq]) => ({ channelId, lastSeq })),
      callbacks: {
        onMessage: (env) => {
          setRateLimited(false); // live traffic: the banner's job is done
          if (!env.channel_id) return;
          handlersRef.current.get(env.channel_id)?.onMessage(env);
        },
        onGap: (channelId, lastSeq) => {
          handlersRef.current.get(channelId)?.onGap(lastSeq);
        },
        onRateLimited: () => setRateLimited(true),
        onUnauthenticated: () => {
          // The server closed us with 4401: rotate the token pair, then
          // reconnect with the fresh access token (immediately — this is
          // a credential change, not a network failure).
          void (async () => {
            try {
              await api.refresh();
              sock.setAccessToken();
            } catch {
              // refresh rejected: the session is dead; api has already
              // dropped it (onSessionLost) and the effect cleanup runs
            }
          })();
        },
        onPhase: (phase) => setWsPhase(phase),
      },
    });
    socketRef.current = sock;
    sock.start();
    return () => {
      sock.stop();
      socketRef.current = null;
    };
  }, [user, api, getAccessToken]);

  const registerHandler = useCallback((channelId: string, handler: ChannelHandler) => {
    handlersRef.current.set(channelId, handler);
    return () => {
      if (handlersRef.current.get(channelId) === handler) handlersRef.current.delete(channelId);
    };
  }, []);

  const subscribe = useCallback((channelId: string, lastSeq: number) => {
    cursorsRef.current.set(channelId, lastSeq);
    // If already subscribed (e.g. re-subscribing after a gap refetch), the
    // server's join/resume is idempotent, so this is always safe.
    socketRef.current?.requestJoin(channelId, lastSeq);
  }, []);

  const updateCursor = useCallback((channelId: string, lastSeq: number) => {
    cursorsRef.current.set(channelId, lastSeq);
  }, []);

  const activeChannel = channels.find((c) => c.id === activeId) ?? null;

  return (
    <div className="flex h-full overflow-hidden">
      <Sidebar
        channels={channels}
        loading={channelsLoading}
        activeId={activeId}
        onSelect={setActiveId}
      />
      <main className="flex min-w-0 flex-1 flex-col bg-shell-900">
        {activeChannel ? (
          <>
            <TopBar channel={activeChannel} wsPhase={wsPhase} />
            {rateLimited && (
              <div className="flex shrink-0 items-center justify-center gap-2 border-b border-warn-400/20 bg-warn-400/10 px-4 py-1.5 text-xs text-warn-300">
                Rate limited — live updates are paused briefly.
              </div>
            )}
            <ChannelView
              key={activeChannel.id}
              channel={activeChannel}
              names={names}
              subscribe={subscribe}
              updateCursor={updateCursor}
              registerHandler={registerHandler}
            />
          </>
        ) : (
          <div className="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center">
            {channelsLoading && <p className="text-sm text-ink-700">Loading…</p>}
            {!channelsLoading && channelsError && (
              <p className="text-sm text-danger-300">{channelsError}</p>
            )}
            {!channelsLoading && !channelsError && (
              <>
                <p className="text-sm font-medium text-ink-500">No channels yet</p>
                <p className="text-xs text-ink-700">
                  The 'general' channel is seeded on first server start.
                </p>
              </>
            )}
          </div>
        )}
      </main>
    </div>
  );
}
