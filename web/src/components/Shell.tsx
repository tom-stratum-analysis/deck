import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type { Channel, DirectoryUser, PresenceBody, TypingBody, WsFrame } from "../types";
import { DeckSocket, type WsPhase } from "../ws/client";
import { ChannelView } from "./ChannelView";
import { Sidebar } from "./Sidebar";
import { TopBar } from "./TopBar";

/** Live-frame + gap + C4 ephemeral handler registered per open channel. */
export interface ChannelHandler {
  onMessage: (env: WsFrame) => void;
  onGap: (lastSeq: number) => void;
  /** C4: a reaction was toggled on a message in this channel. */
  onReaction?: (env: WsFrame) => void;
}

/** Per-channel unread bookkeeping: last = newest seq, read = watermark. */
interface UnreadMeta {
  last: number;
  read: number;
}

const TYPING_DECAY_MS = 3000;

export function Shell() {
  const { user, api, getAccessToken } = useAuth();
  const [channels, setChannels] = useState<Channel[]>([]);
  const [channelsLoading, setChannelsLoading] = useState(true);
  const [channelsError, setChannelsError] = useState<string | null>(null);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [names, setNames] = useState<ReadonlyMap<string, string>>(new Map());
  const [wsPhase, setWsPhase] = useState<WsPhase>("connecting");
  const [rateLimited, setRateLimited] = useState(false);
  // C4: per-channel unread state (initialized from GET /channels, then kept
  // live by WS message envelopes). Sidebar badge = last - read.
  const [unreadMeta, setUnreadMeta] = useState<ReadonlyMap<string, UnreadMeta>>(new Map());
  // C4: per-channel presence roster (user ids connected NOW on the channel),
  // seeded by join_ok, then patched by ephemeral presence events.
  const [presence, setPresence] = useState<ReadonlyMap<string, string[]>>(new Map());
  // C4: per-channel typing users (ephemeral; decays after 3 s of silence).
  const [typing, setTyping] = useState<ReadonlyMap<string, string[]>>(new Map());

  const socketRef = useRef<DeckSocket | null>(null);
  const handlersRef = useRef<Map<string, ChannelHandler>>(new Map());
  /** channelId -> newest seq seen; drives WS resume on (re)connect. */
  const cursorsRef = useRef<Map<string, number>>(new Map());
  /** Mirror of activeId for callbacks (the socket effect closes over it once). */
  const activeIdRef = useRef<string | null>(null);
  activeIdRef.current = activeId;
  /** Typing timestamps (channel -> user -> last-seen ms) for 3 s decay. */
  const typingTimesRef = useRef<Map<string, Map<string, number>>>(new Map());
  /** Mark-read coalescing: newest seq per channel, flushed as one POST batch. */
  const readQueuedRef = useRef<Map<string, number>>(new Map());
  const readTimerRef = useRef<number | null>(null);

  // Channel list + user directory, once per session.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [chs, dir] = await Promise.all([api.channels(), api.users()]);
        if (cancelled) return;
        setChannels(chs);
        setNames(new Map(dir.map((d: DirectoryUser) => [d.id, d.display_name] as [string, string])));
        // C4: seed unread state from the list (single source: the server's
        // last_message_seq / last_read_seq annotation).
        setUnreadMeta(
          new Map(chs.map((c) => [c.id, { last: c.last_message_seq, read: c.last_read_seq }] as [string, UnreadMeta])),
        );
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

  /**
   * C4: queue a read-watermark advance (monotonic server-side). Coalesced
   * to one POST per channel per 300 ms burst — a message flood while the
   * channel is open must not hammer the endpoint.
   */
  const queueRead = useCallback(
    (channelId: string, seq: number) => {
      if (seq <= 0) return;
      const prev = readQueuedRef.current.get(channelId) ?? 0;
      readQueuedRef.current.set(channelId, Math.max(prev, seq));
      if (readTimerRef.current !== null) return;
      readTimerRef.current = window.setTimeout(() => {
        readTimerRef.current = null;
        const queued = [...readQueuedRef.current.entries()];
        readQueuedRef.current = new Map();
        for (const [cid, s] of queued) {
          void api
            .markRead(cid, s)
            .then((stored) => {
              setUnreadMeta((m) => {
                const next = new Map(m);
                const meta = next.get(cid);
                if (meta) next.set(cid, { ...meta, read: Math.max(meta.read, stored) });
                return next;
              });
            })
            .catch(() => {
              // transient: the next message (or reopening the channel) retries
            });
        }
      }, 300);
    },
    [api],
  );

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
          const cid = env.channel_id;
          const seq = env.seq ?? 0;
          // C4: advance the channel's newest-seq; mark read when it is the
          // open channel (viewing keeps a channel clean).
          if (seq > 0) {
            setUnreadMeta((m) => {
              const next = new Map(m);
              const meta = next.get(cid) ?? { last: 0, read: 0 };
              next.set(cid, { ...meta, last: Math.max(meta.last, seq) });
              return next;
            });
            if (activeIdRef.current === cid) queueRead(cid, seq);
          }
          handlersRef.current.get(cid)?.onMessage(env);
        },
        onGap: (channelId, lastSeq) => {
          handlersRef.current.get(channelId)?.onGap(lastSeq);
        },
        // C4: join acknowledged — seed the presence roster for the channel.
        onJoinOk: (channelId, online) => {
          setPresence((m) => {
            const next = new Map(m);
            next.set(channelId, online);
            return next;
          });
        },
        // C4: others typing (self-echo already dropped server-side).
        onTyping: (env) => {
          const body = env.body as TypingBody | undefined;
          if (!env.channel_id || !body?.user_id) return;
          const perChannel =
            typingTimesRef.current.get(env.channel_id) ?? new Map<string, number>();
          if (body.on) perChannel.set(body.user_id, Date.now());
          else perChannel.delete(body.user_id);
          typingTimesRef.current.set(env.channel_id, perChannel);
          setTyping((m) => {
            const next = new Map(m);
            if (perChannel.size > 0) next.set(env.channel_id as string, [...perChannel.keys()]);
            else next.delete(env.channel_id as string);
            return next;
          });
        },
        // C4: presence transition — patch the roster (join_ok re-seeds it on
        // every (re)connect, so this only ever refines a current roster).
        onPresence: (env) => {
          const body = env.body as PresenceBody | undefined;
          if (!env.channel_id || !body?.user_id) return;
          const cid = env.channel_id;
          setPresence((m) => {
            const roster = new Set(m.get(cid) ?? []);
            if (body.online) roster.add(body.user_id);
            else roster.delete(body.user_id);
            const next = new Map(m);
            if (roster.size > 0) next.set(cid, [...roster]);
            else next.delete(cid);
            return next;
          });
        },
        // C4: reactions — route to the channel's view for pill reconciliation.
        onReaction: (env) => {
          if (env.channel_id) handlersRef.current.get(env.channel_id)?.onReaction?.(env);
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
      if (readTimerRef.current !== null) {
        window.clearTimeout(readTimerRef.current);
        readTimerRef.current = null;
      }
      sock.stop();
      socketRef.current = null;
    };
  }, [user, api, getAccessToken, queueRead]);

  // C4: typing indicators decay after 3 s of silence (the client re-announces
  // every 1.5 s while actively typing, so a live typist never drops out).
  useEffect(() => {
    const t = window.setInterval(() => {
      const now = Date.now();
      let changed = false;
      for (const [cid, perChannel] of typingTimesRef.current) {
        let touched = false;
        for (const [uid, ts] of perChannel) {
          if (now - ts > TYPING_DECAY_MS) {
            perChannel.delete(uid);
            touched = true;
          }
        }
        if (touched) {
          changed = true;
          if (perChannel.size === 0) typingTimesRef.current.delete(cid);
        }
      }
      if (changed) {
        setTyping(
          new Map([...typingTimesRef.current.entries()].map(([cid, pc]) => [cid, [...pc.keys()]])),
        );
      }
    }, 1000);
    return () => window.clearInterval(t);
  }, []);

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

  const sendTyping = useCallback((channelId: string, on: boolean) => {
    socketRef.current?.sendTyping(channelId, on);
  }, []);

  // C4: opening a channel marks it read (up to its current newest seq).
  const selectChannel = useCallback(
    (id: string) => {
      setActiveId(id);
      setUnreadMeta((m) => {
        const meta = m.get(id);
        if (meta && meta.last > meta.read) queueRead(id, meta.last);
        return m;
      });
    },
    [queueRead],
  );

  const activeChannel = channels.find((c) => c.id === activeId) ?? null;

  // C4: sidebar badges — unread count per channel (last - read).
  const unreadCounts = new Map<string, number>();
  for (const [cid, meta] of unreadMeta) {
    const n = Math.max(0, meta.last - meta.read);
    if (n > 0) unreadCounts.set(cid, n);
  }

  // C4: presence roster + typing names for the open channel.
  const presenceUsers = activeId
    ? (presence.get(activeId) ?? []).map((id) => ({ id, name: names.get(id) ?? "Unknown" }))
    : [];
  const typingNames = activeId
    ? (typing.get(activeId) ?? []).map((id) => names.get(id) ?? "Unknown")
    : [];

  return (
    <div className="flex h-full overflow-hidden">
      <Sidebar
        channels={channels}
        loading={channelsLoading}
        activeId={activeId}
        onSelect={selectChannel}
        unread={unreadCounts}
      />
      <main className="flex min-w-0 flex-1 flex-col bg-shell-900">
        {activeChannel ? (
          <>
            <TopBar channel={activeChannel} wsPhase={wsPhase} presence={presenceUsers} />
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
              typingUsers={typingNames}
              sendTyping={sendTyping}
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
