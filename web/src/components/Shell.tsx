import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type {
  Channel,
  DirectoryUser,
  Message,
  NotificationBody,
  NotificationItem,
  PresenceBody,
  TypingBody,
  WsFrame,
} from "../types";
import { DeckSocket, type WsPhase } from "../ws/client";
import { G_IDLE, shouldHandleKeydown, stepGSequence, type GSequenceState } from "../keyboard";
import { emitUnread } from "../desktop-bridge";
import { AdminConsole } from "./AdminConsole";
import { ChannelView } from "./ChannelView";
import { CommandPalette } from "./CommandPalette";
import { KeyboardHelp } from "./KeyboardHelp";
import { NotificationBell } from "./NotificationBell";
import { RequestsBoard } from "./RequestsBoard";
import { SavedList } from "./SavedList";
import { SettingsModal } from "./SettingsModal";
import { Sidebar, sortChannels, type MainView } from "./Sidebar";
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
  // C12a: overlays that own the keyboard while open — the global keydown
  // handler gates on their combined state (shouldHandleKeydown).
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [helpOpen, setHelpOpen] = useState(false);
  const [huddleOpen, setHuddleOpen] = useState(false);
  // C12a: DND state for the palette label (null = not fetched yet).
  // Finding (documented): C6's DND is a MANUAL OVERRIDE — user_settings
  // carries dnd_override_until (unix seconds) plus a daily schedule. There
  // is no dedicated toggle endpoint, so the palette flips the override
  // on (1 hour) / off via the existing GET/PUT /me/settings.
  const [dndOn, setDndOn] = useState<boolean | null>(null);
  // C12a: keyboard message navigation — the highlighted row index in the
  // open channel (oldest-first) + a "open this thread" request.
  const [activeIndex, setActiveIndex] = useState<number | null>(null);
  const [threadRequest, setThreadRequest] = useState<{ messageId: string; nonce: number } | null>(null);
  // C12a: the palette's "New feature request" nonce (bump -> the board
  // opens the composer and focuses its title input).
  const [requestComposerNonce, setRequestComposerNonce] = useState(0);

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
  // C12a: mirrors for the global keydown handler (registered once — reading
  // fresh values through refs keeps the listener stable across renders).
  const overlayOpenRef = useRef(false);
  overlayOpenRef.current = paletteOpen || helpOpen || huddleOpen || settingsOpen;
  const viewRef = useRef(view);
  viewRef.current = view;
  const userRef = useRef(user);
  userRef.current = user;
  /** C12a: the g-then-X sequence machine (a pure fn in keyboard.ts drives it). */
  const gSeqRef = useRef<GSequenceState>(G_IDLE);
  /** C12a: last keyboard-navigation snapshot ChannelView reported. */
  const navRef = useRef<{ count: number; active: Message | null }>({ count: 0, active: null });
  const activeIndexRef = useRef<number | null>(null);
  activeIndexRef.current = activeIndex;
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
      // C12a: a new channel starts with no keyboard highlight.
      setActiveIndex(null);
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

  // C12a: command palette actions — every item is built from state the
  // Shell already holds (channels, role, DND override); no new endpoints.
  const openPalette = useCallback(() => {
    setPaletteOpen(true);
  }, []);

  const paletteGotoChannel = useCallback(
    (id: string) => {
      // A plain channel select lands at the default position — the
      // rationale for NOT passing ?focus=none is documented in
      // CommandPalette.tsx (the C6 focus machinery would page backwards
      // hunting for a message id literally called "none").
      setView("channels");
      selectChannel(id);
    },
    [selectChannel],
  );

  const paletteNewRequest = useCallback(() => {
    setView("requests");
    setBellOpen(false);
    setRequestComposerNonce((n) => n + 1);
  }, []);

  const paletteToggleDnd = useCallback(() => {
    void (async () => {
      try {
        const s = await api.getSettings();
        const on = s.dnd_override_until !== null && s.dnd_override_until * 1000 > Date.now();
        const saved = await api.updateSettings({
          ...s,
          dnd_override_until: on ? null : Math.floor(Date.now() / 1000) + 3600,
        });
        setDndOn(
          saved.dnd_override_until !== null && saved.dnd_override_until * 1000 > Date.now(),
        );
      } catch {
        // non-fatal: the label reverts to neutral on the next open
      }
    })();
  }, [api]);

  // C12a: fetch the DND override only while the palette is open — the
  // label must reflect the current state, and this stays off the hot path.
  useEffect(() => {
    if (!paletteOpen) return;
    let cancelled = false;
    setDndOn(null);
    void api
      .getSettings()
      .then((s) => {
        if (!cancelled)
          setDndOn(s.dnd_override_until !== null && s.dnd_override_until * 1000 > Date.now());
      })
      .catch(() => {
        if (!cancelled) setDndOn(null);
      });
    return () => {
      cancelled = true;
    };
  }, [paletteOpen, api]);

  // C12a: ChannelView reports its keyboard-navigation snapshot (window
  // size + the highlighted message) so Enter/p/b can act on the right
  // message without the Shell keeping a second copy of the list.
  const handleNavChange = useCallback((nav: { count: number; active: Message | null }) => {
    navRef.current = nav;
  }, []);

  // C12a: THE global keyboard map — one handler (see keyboard.ts, the
  // single source of truth that also drives the help overlay). Gated by
  // shouldHandleKeydown: never while typing, and never while an overlay
  // owns the keyboard (the palette/help/huddle/settings handle their own).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const el = e.target instanceof HTMLElement ? e.target : null;
      if (
        !shouldHandleKeydown({
          tag: el?.tagName ?? "",
          isContentEditable: el?.isContentEditable ?? false,
          overlayOpen: overlayOpenRef.current,
        })
      ) {
        return;
      }
      // Ctrl+K / Cmd+K — open (or close) the command palette.
      if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((o) => !o);
        return;
      }
      // ? — toggle the keyboard help overlay.
      if (e.key === "?") {
        e.preventDefault();
        setHelpOpen((o) => !o);
        return;
      }
      // Alt+1..9 — jump to channel N in sidebar order (1-based, e.code so
      // it is layout-independent). An index beyond the list (or an empty
      // list) is a no-op with no error: the shortcut simply does not exist
      // beyond the first nine visible channels.
      if (e.altKey && !e.ctrlKey && !e.metaKey && /^Digit[1-9]$/.test(e.code)) {
        e.preventDefault();
        const ch = sortChannels(channelsRef.current)[Number(e.code.slice(5)) - 1];
        if (!ch) return;
        setView("channels");
        selectChannel(ch.id);
        return;
      }
      // g-then-X — view navigation (the pure machine owns window/expiry).
      const lower = e.key.toLowerCase();
      if (lower.length === 1 && (lower === "g" || gSeqRef.current.pending)) {
        const wasPending = gSeqRef.current.pending;
        const step = stepGSequence(gSeqRef.current, lower, Date.now());
        gSeqRef.current = step.state;
        if (step.action === "admin") {
          if (userRef.current?.role !== "admin") return; // spec: else no-op
          handleView("admin");
        } else if (step.action) {
          handleView(step.action);
        } else if (wasPending && lower !== "g") {
          return; // the keypress was consumed cancelling the pending 'g'
        }
        if (step.action) return;
      }
      // Channel-view message navigation (the first arrow starts on the
      // newest message of the loaded window).
      if (viewRef.current !== "channels") return;
      const nav = navRef.current;
      if (e.key === "ArrowUp" || e.key === "ArrowDown") {
        e.preventDefault();
        if (nav.count === 0) return;
        setActiveIndex((a) => {
          const cur = a ?? nav.count - 1;
          return e.key === "ArrowDown" ? Math.min(nav.count - 1, cur + 1) : Math.max(0, cur - 1);
        });
        return;
      }
      if (activeIndexRef.current === null) return;
      const msg = nav.active;
      if (!msg) return;
      if (e.key === "Enter") {
        // preventDefault also stops a focused button re-firing on Enter.
        e.preventDefault();
        setThreadRequest({ messageId: msg.id, nonce: Date.now() });
        return;
      }
      if ((e.key === "p" || e.key === "P") && !e.ctrlKey && !e.metaKey && !e.altKey) {
        if (userRef.current?.role !== "admin") return; // pin is admin-only
        e.preventDefault();
        const cid = activeIdRef.current;
        if (cid) void api.pinMessage(cid, msg.id).catch(() => {});
        return;
      }
      if ((e.key === "b" || e.key === "B") && !e.ctrlKey && !e.metaKey && !e.altKey) {
        e.preventDefault();
        const cid = activeIdRef.current;
        if (cid) void api.saveMessage(cid, msg.id).catch(() => {});
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [api, handleView, selectChannel]);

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
        {/* C12a: view-switch fade — the content area is keyed by the active
         * view, so every switch replays the 120 ms fade-in (see index.css). */}
        <div key={view} className="deck-fade-in flex min-h-0 flex-1 flex-col">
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
              // C12a: the palette's "New feature request" expands the
              // composer and focuses its title input.
              focusComposer={requestComposerNonce}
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
              // C12a: palette hint chip + huddle modal state (the global
              // key handler goes inert while the huddle owns the keyboard).
              onOpenPalette={openPalette}
              onHuddleToggle={setHuddleOpen}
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
              // C12a: keyboard message navigation (highlight + actions).
              activeIndex={activeIndex}
              onNavChange={handleNavChange}
              threadRequest={threadRequest}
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
        </div>
      </main>
      {/* C12a: the command palette (Ctrl+K) — rendered only while open so
       * it can take and restore focus cleanly (see CommandPalette.tsx). */}
      {paletteOpen && (
        <CommandPalette
          channels={channels}
          isAdmin={user?.role === "admin"}
          dndOn={dndOn}
          onClose={() => setPaletteOpen(false)}
          onGotoChannel={paletteGotoChannel}
          onGotoView={handleView}
          onNewRequest={paletteNewRequest}
          onOpenSettings={() => setSettingsOpen(true)}
          onToggleDnd={paletteToggleDnd}
          onLogout={clearSession}
        />
      )}
      {/* C12a: the keyboard help overlay, rendered from KEYBOARD_MAP. */}
      <KeyboardHelp open={helpOpen} onClose={() => setHelpOpen(false)} />
      {/* C6: personal settings (DND override + daily schedule, email digest). */}
      <SettingsModal open={settingsOpen} onClose={() => setSettingsOpen(false)} />
    </div>
  );
}
