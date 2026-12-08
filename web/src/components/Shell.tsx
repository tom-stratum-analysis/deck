import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type {
  Channel,
  DirectoryUser,
  NotificationBody,
  NotificationItem,
  PresenceBody,
  TypingBody,
  WsFrame,
} from "../types";
import { DeckSocket, type WsPhase } from "../ws/client";
import { emitUnread } from "../desktop-bridge";
import { AdminConsole } from "./AdminConsole";
import { ChannelView } from "./ChannelView";
import { NotificationBell } from "./NotificationBell";
import { RequestsBoard } from "./RequestsBoard";
import { SavedList } from "./SavedList";
import { SettingsModal } from "./SettingsModal";
import { Sidebar, type MainView } from "./Sidebar";
import { TopBar } from "./TopBar";
import { BookmarkIcon, GearIcon, LightbulbIcon } from "./icons";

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

export function Shell({ huddleEnabled }: { huddleEnabled: boolean }) {
  const { user, api, getAccessToken, clearSession } = useAuth();
  const [channels, setChannels] = useState<Channel[]>([]);
  const [channelsLoading, setChannelsLoading] = useState(true);
  const [channelsError, setChannelsError] = useState<string | null>(null);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [names, setNames] = useState<ReadonlyMap<string, string>>(new Map());
  // C9: bot identities (user ids flagged is_bot in the directory) — drives
  // the BOT badge + slate avatar in ChannelView/ThreadPane.
  const [botIds, setBotIds] = useState<ReadonlySet<string>>(new Set());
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
  // C6/C8a: which main pane is showing (channels | admin | requests board).
  const [view, setView] = useState<MainView>("channels");
  // C8a: bell deep link -> the request card to scroll to + highlight.
  const [requestFocus, setRequestFocus] = useState<string | null>(null);
  // C8a: bumped on every user-lane `request_update` frame; the board
  // (when mounted) refetches from the server on each bump.
  const [requestRefresh, setRequestRefresh] = useState(0);
  // C6: recent notifications for the bell (newest first) + live unread total.
  const [notifItems, setNotifItems] = useState<NotificationItem[]>([]);
  const [notifUnread, setNotifUnread] = useState(0);
  const [bellOpen, setBellOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // C6: jump-to-message for the already-open channel (no-remount clicks).
  const [focusRequest, setFocusRequest] = useState<{ messageId: string; nonce: number } | null>(null);

  const socketRef = useRef<DeckSocket | null>(null);
  const handlersRef = useRef<Map<string, ChannelHandler>>(new Map());
  /** channelId -> newest seq seen; drives WS resume on (re)connect. */
  const cursorsRef = useRef<Map<string, number>>(new Map());
  /** Mirror of activeId for callbacks (the socket effect closes over it once). */
  const activeIdRef = useRef<string | null>(null);
  activeIdRef.current = activeId;
  /** C6: mirror of the channel list, for the socket's notification labels. */
  const channelsRef = useRef<Channel[]>(channels);
  channelsRef.current = channels;
  /** C8a: mirror of the bell panel's open state for the socket callback. */
  const bellOpenRef = useRef(bellOpen);
  bellOpenRef.current = bellOpen;
  /** Typing timestamps (channel -> user -> last-seen ms) for 3 s decay. */
  const typingTimesRef = useRef<Map<string, Map<string, number>>>(new Map());
  /** C9: mirror of the directory size, for the re-fetch-on-return guard. */
  const namesRef = useRef<ReadonlyMap<string, string>>(new Map());
  namesRef.current = names;
  /** C9: the view before the latest one (re-fetch only on real transitions). */
  const prevViewRef = useRef<MainView>("channels");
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
        // C9: seed the bot set from the same directory fetch (is_bot rides
        // on each row — one request, no extra round trip).
        setBotIds(new Set(dir.filter((d: DirectoryUser) => d.is_bot).map((d) => d.id)));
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

  // C9: re-seed the directory (names + bot set) when COMING BACK to the
  // channel view — a bot created in the admin console appears in the
  // channel immediately (the directory is the client's only source of
  // is_bot). Guarded: only on a real transition, and only once the first
  // directory load has landed (no double-fetch at startup).
  useEffect(() => {
    const was = prevViewRef.current;
    prevViewRef.current = view;
    if (view !== "channels" || was === "channels" || namesRef.current.size === 0) return;
    let cancelled = false;
    api
      .users()
      .then((dir) => {
        if (cancelled) return;
        setNames(new Map(dir.map((d) => [d.id, d.display_name] as [string, string])));
        setBotIds(new Set(dir.filter((d) => d.is_bot).map((d) => d.id)));
      })
      .catch(() => {
        // non-fatal: the previous directory stays put
      });
    return () => {
      cancelled = true;
    };
  }, [api, view]);

  // C6: seed the bell with the most recent notifications + the unread total.
  useEffect(() => {
    let cancelled = false;
    void api
      .listNotifications({ limit: 50 })
      .then((r) => {
        if (cancelled) return;
        setNotifItems(r.items);
        setNotifUnread(r.unread_total);
      })
      .catch(() => {
        // non-fatal: the bell stays empty until the next WS event or reload
      });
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
        // C6: a notification arrived (user-lane, seq-less ephemeral) —
        // prepend it to the bell and bump the badge. The sender never gets
        // one for their own messages.
        onNotification: (env) => {
          const b = env.body as NotificationBody | undefined;
          if (!b) return;
          const ch = channelsRef.current.find((c) => c.id === b.channel_id);
          const item: NotificationItem = {
            id: b.notification_id,
            kind: b.kind,
            channel_id: b.channel_id,
            channel_name: ch?.name ?? "—",
            message_id: b.message_id,
            // C8a: message-derived rows never link to a request card.
            request_id: null,
            preview: b.preview,
            sender_display_name: b.sender_display_name,
            created_at: new Date(env.ts_ms ?? Date.now()).toISOString(),
            read_at: null,
          };
          setNotifItems((prev) => [item, ...prev].slice(0, 50));
          setNotifUnread((n) => n + 1);
        },
        // C8a: one of the user's requests was created/triaged (user-lane,
        // seq-less). The server already inserted the 'request_update' bell
        // row, so: bump the badge, resync the panel if it's open, and bump
        // the board's refresh key (it refetches; the frame carries no card
        // payload, so the server stays the source of truth).
        onRequestUpdate: () => {
          setRequestRefresh((k) => k + 1);
          setNotifUnread((n) => n + 1);
          if (bellOpenRef.current) {
            void api
              .listNotifications({ limit: 50 })
              .then((r) => {
                setNotifItems(r.items);
                setNotifUnread(r.unread_total);
              })
              .catch(() => {
                // non-fatal: the panel re-syncs on its next open
              });
          }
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
        // C6: an admin deactivated this account — a reconnect cannot
        // recover; drop the whole session back to the login page.
        onDisabled: clearSession,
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
  }, [user, api, getAccessToken, queueRead, clearSession]);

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

  // C6/C8a: switch main pane; returning to channels opens one if none is
  // active. (Requests needs no special handling — the board loads itself.)
  const handleView = useCallback(
    (v: MainView) => {
      setView(v);
      setBellOpen(false);
      if (v === "channels" && activeIdRef.current === null && channelsRef.current.length > 0) {
        const first =
          channelsRef.current.find((c) => c.name === "general") ?? channelsRef.current[0];
        if (first) selectChannel(first.id);
      }
    },
    [selectChannel],
  );

  // C6: the user left a team channel — drop it from the rail.
  const handleLeft = useCallback(
    (channelId: string) => {
      const next = channelsRef.current.filter((c) => c.id !== channelId);
      setChannels(next);
      setUnreadMeta((m) => {
        const copy = new Map(m);
        copy.delete(channelId);
        return copy;
      });
      if (activeIdRef.current === channelId) {
        const fallback = next.find((c) => c.name === "general") ?? next[0] ?? null;
        if (fallback) selectChannel(fallback.id);
        else setActiveId(null);
      }
    },
    [selectChannel],
  );

  // C6: open a notification — mark read, navigate, and jump to the message.
  // The ?focus= query param drives ChannelView on (re)mount (a different
  // channel); the focusRequest prop drives the already-open channel.
  // C8a: 'request_update' rows deep-link to the board's card instead.
  const openNotification = useCallback(
    (n: NotificationItem) => {
      setBellOpen(false);
      if (n.read_at === null) {
        void api
          .markNotificationsRead({ ids: [n.id] })
          .then(() => {
            const now = new Date().toISOString();
            setNotifItems((prev) =>
              prev.map((x) => (x.id === n.id && x.read_at === null ? { ...x, read_at: now } : x)),
            );
            setNotifUnread((c) => Math.max(0, c - 1));
          })
          .catch(() => {
            // non-fatal: the item simply keeps its dot
          });
      }
      if (n.kind === "request_update") {
        // The board scrolls to + highlights the card once it has loaded.
        setView("requests");
        if (n.request_id) setRequestFocus(n.request_id);
        return;
      }
      setView("channels");
      // 'request_update' already returned above, so the remaining kinds
      // (mention/here/all) always carry a message id.
      const messageId = n.message_id ?? "";
      const url = new URL(window.location.href);
      url.searchParams.set("focus", messageId);
      window.history.pushState(null, "", url.pathname + url.search);
      if (activeIdRef.current !== n.channel_id) selectChannel(n.channel_id);
      setFocusRequest({ messageId, nonce: Date.now() });
    },
    [api, selectChannel],
  );

  // C8b: open a saved item — the same jump mechanics as a notification
  // click (?focus= drives a channel (re)mount; focusRequest drives the
  // already-open channel).
  const openSaved = useCallback(
    (channelId: string, messageId: string) => {
      setView("channels");
      const url = new URL(window.location.href);
      url.searchParams.set("focus", messageId);
      window.history.pushState(null, "", url.pathname + url.search);
      if (activeIdRef.current !== channelId) selectChannel(channelId);
      setFocusRequest({ messageId, nonce: Date.now() });
    },
    [selectChannel],
  );

  // C6: mark the whole inbox read.
  const markAllRead = useCallback(() => {
    void api
      .markNotificationsRead({ all: true })
      .then(() => {
        const now = new Date().toISOString();
        setNotifItems((prev) => prev.map((x) => (x.read_at === null ? { ...x, read_at: now } : x)));
        setNotifUnread(0);
      })
      .catch(() => {
        // non-fatal
      });
  }, [api]);

  const activeChannel = channels.find((c) => c.id === activeId) ?? null;

  // C4: sidebar badges — unread count per channel (last - read).
  const unreadCounts = new Map<string, number>();
  for (const [cid, meta] of unreadMeta) {
    const n = Math.max(0, meta.last - meta.read);
    if (n > 0) unreadCounts.set(cid, n);
  }

  // C10b: desktop tray badge — emit the total unread whenever it changes.
  // One cheap event per change; no throttling needed. No-op in plain
  // browsers (the bridge guards on Tauri internals).
  const totalUnread = Array.from(unreadCounts.values()).reduce((sum, n) => sum + n, 0);
  useEffect(() => {
    void emitUnread(totalUnread);
  }, [totalUnread]);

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
        activeId={view === "channels" ? activeId : null}
        onSelect={(id) => {
          setView("channels");
          selectChannel(id);
        }}
        unread={unreadCounts}
        isAdmin={user?.role === "admin"}
        view={view}
        onView={handleView}
      />
      <main className="flex min-w-0 flex-1 flex-col bg-shell-900">
        {view === "admin" && user?.role === "admin" ? (
          <AdminConsole />
        ) : view === "requests" ? (
          <>
            {/* C8a: the board's own slim header — the channel TopBar's
             * per-channel menu (notify level, leave) has no meaning here,
             * but the live badge + bell + settings stay (notifications
             * still arrive while the board is open). */}
            <header className="flex h-14 shrink-0 items-center gap-2.5 border-b border-shell-600/30 bg-shell-900 px-4">
              <LightbulbIcon className="h-4.5 w-4.5 shrink-0 text-brand-300" />
              <h1 className="text-[15px] font-semibold tracking-wide text-ink-100">Requests</h1>
              <div className="ml-auto flex shrink-0 items-center gap-2.5">
                <span
                  className={`flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-medium tracking-wide ${
                    wsPhase === "open" || wsPhase === "resuming"
                      ? "border-brand-500/30 bg-brand-900/40 text-brand-300"
                      : "border-warn-400/30 bg-warn-400/10 text-warn-300"
                  }`}
                  title={
                    wsPhase === "open" || wsPhase === "resuming"
                      ? "Connected to the realtime gateway"
                      : "Reconnecting to the gateway"
                  }
                >
                  <span
                    className={`h-1.5 w-1.5 rounded-full ${
                      wsPhase === "open" || wsPhase === "resuming"
                        ? "bg-brand-400"
                        : "animate-pulse bg-warn-400"
                    }`}
                  />
                  {wsPhase === "open" || wsPhase === "resuming" ? "live" : "reconnecting"}
                </span>
                <NotificationBell
                  items={notifItems}
                  unread={notifUnread}
                  open={bellOpen}
                  onToggle={() => setBellOpen((o) => !o)}
                  onOpenItem={openNotification}
                  onMarkAllRead={markAllRead}
                />
                <button
                  type="button"
                  onClick={() => setSettingsOpen(true)}
                  title="Settings"
                  className="rounded-md p-2 text-ink-500 transition-colors hover:bg-shell-750 hover:text-ink-300"
                >
                  <GearIcon className="h-5 w-5" />
                </button>
              </div>
            </header>
            <RequestsBoard
              focusId={requestFocus}
              onFocusConsumed={() => setRequestFocus(null)}
              refreshKey={requestRefresh}
            />
          </>
        ) : view === "saved" ? (
          <>
            {/* C8b: the Saved view's own slim header — same shape as the
             * Requests header (live badge + bell + settings stay live). */}
            <header className="flex h-14 shrink-0 items-center gap-2.5 border-b border-shell-600/30 bg-shell-900 px-4">
              <BookmarkIcon className="h-4.5 w-4.5 shrink-0 text-brand-300" />
              <h1 className="text-[15px] font-semibold tracking-wide text-ink-100">Saved</h1>
              <div className="ml-auto flex shrink-0 items-center gap-2.5">
                <span
                  className={`flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-medium tracking-wide ${
                    wsPhase === "open" || wsPhase === "resuming"
                      ? "border-brand-500/30 bg-brand-900/40 text-brand-300"
                      : "border-warn-400/30 bg-warn-400/10 text-warn-300"
                  }`}
                  title={
                    wsPhase === "open" || wsPhase === "resuming"
                      ? "Connected to the realtime gateway"
                      : "Reconnecting to the gateway"
                  }
                >
                  <span
                    className={`h-1.5 w-1.5 rounded-full ${
                      wsPhase === "open" || wsPhase === "resuming"
                        ? "bg-brand-400"
                        : "animate-pulse bg-warn-400"
                    }`}
                  />
                  {wsPhase === "open" || wsPhase === "resuming" ? "live" : "reconnecting"}
                </span>
                <NotificationBell
                  items={notifItems}
                  unread={notifUnread}
                  open={bellOpen}
                  onToggle={() => setBellOpen((o) => !o)}
                  onOpenItem={openNotification}
                  onMarkAllRead={markAllRead}
                />
                <button
                  type="button"
                  onClick={() => setSettingsOpen(true)}
                  title="Settings"
                  className="rounded-md p-2 text-ink-500 transition-colors hover:bg-shell-750 hover:text-ink-300"
                >
                  <GearIcon className="h-5 w-5" />
                </button>
              </div>
            </header>
            <SavedList onOpen={openSaved} />
          </>
        ) : activeChannel ? (
          <>
            <TopBar
              channel={activeChannel}
              wsPhase={wsPhase}
              presence={presenceUsers}
              onOpenSettings={() => setSettingsOpen(true)}
              onLeft={handleLeft}
              // C11: voice huddles — the mic button is only visible when
              // the server says voice is configured (boot probe).
              huddleEnabled={huddleEnabled}
              bell={
                <NotificationBell
                  items={notifItems}
                  unread={notifUnread}
                  open={bellOpen}
                  onToggle={() => setBellOpen((o) => !o)}
                  onOpenItem={openNotification}
                  onMarkAllRead={markAllRead}
                />
              }
            />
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
              focusRequest={focusRequest}
              // C9: bot badge + slash-command composer.
              botIds={botIds}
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
      {/* C6: personal settings (DND override + daily schedule, email digest). */}
      <SettingsModal open={settingsOpen} onClose={() => setSettingsOpen(false)} />
    </div>
  );
}
