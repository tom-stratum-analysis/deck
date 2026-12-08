import { useCallback, useEffect, useRef, useState, type DragEvent } from "react";
import { Virtuoso, type VirtuosoHandle } from "react-virtuoso";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type { Channel, ChannelPin, Message, ReactionEventBody, WsFrame } from "../types";
import type { ChannelHandler } from "./Shell";
import { Composer } from "./Composer";
import { MessageRow } from "./MessageRow";
import { ThreadPane } from "./ThreadPane";
import { useAttachments } from "./useAttachments";
import { ChevronIcon, CloseIcon, PinIcon } from "./icons";

const PAGE_SIZE = 100;
const THREAD_PAGE_LIMIT = 100;
/** Bounded forward-pagination loop when opening a long thread. */
const THREAD_MAX_PAGES = 5;
/** C6: bounded backwards paging when jumping to a focused message. */
const FOCUS_MAX_PAGES = 5;
// i64 max: "everything older than infinity" — the latest page via `before`.
const SEQ_MAX = 9223372036854775807;

let tempCounter = 0;
function tempId(): string {
  tempCounter += 1;
  return `temp-${Date.now()}-${tempCounter}`;
}

/**
 * Upsert by message id (dedupe), append otherwise. Live WS frames arrive in
 * seq order and REST pages are contiguous windows, so a plain append stays
 * ordered; out-of-order arrivals are repaired by the server's gap contract.
 */
function upsert(list: Message[], msg: Message): Message[] {
  const i = list.findIndex((m) => m.id === msg.id);
  if (i >= 0) {
    const next = list.slice();
    next[i] = msg;
    return next;
  }
  return [...list, msg];
}

/**
 * C4: apply a reaction event to one message's grouped reactions.
 * `changed` = the event's user now HAS the reaction (added) vs not
 * (removed); `count` is the server-authoritative total. Idempotent, so an
 * optimistic local move and the WS echo of the same change converge.
 */
function applyReaction(m: Message, ev: ReactionEventBody): Message {
  const list = (m.reactions ?? []).slice();
  const entry = list.find((r) => r.emoji === ev.emoji);
  const userIds = entry
    ? ev.changed
      ? entry.user_ids.includes(ev.user_id)
        ? entry.user_ids
        : [...entry.user_ids, ev.user_id]
      : entry.user_ids.filter((u) => u !== ev.user_id)
    : ev.changed
      ? [ev.user_id]
      : [];
  if (ev.changed || (entry && ev.count > 0)) {
    if (entry) {
      list[list.indexOf(entry)] = { emoji: ev.emoji, count: ev.count, user_ids: userIds };
    } else {
      list.push({ emoji: ev.emoji, count: ev.count, user_ids: userIds });
    }
  } else if (entry) {
    list.splice(list.indexOf(entry), 1);
  }
  return { ...m, reactions: list };
}

/** C4: open thread pane state (one thread open at a time). */
interface ThreadState {
  rootId: string;
  replies: Message[];
  loading: boolean;
  error: string | null;
}

/**
 * The message pane for one channel: REST-paged history (Virtuoso), live WS
 * frames, optimistic sends, and WS-gap recovery. Remounted per channel
 * (keyed in Shell) so state never leaks across channels.
 */
export function ChannelView({
  channel,
  names,
  subscribe,
  updateCursor,
  registerHandler,
  typingUsers,
  sendTyping,
  focusRequest,
  // C9: bot identities (BOT badge + slate avatar on their messages).
  botIds,
  // C12a: keyboard message navigation (the Shell owns the global keys).
  activeIndex,
  onNavChange,
  threadRequest,
}: {
  channel: Channel;
  /** user_id -> display_name (session-level directory). */
  names: ReadonlyMap<string, string>;
  /** Record the newest seq and (re)subscribe on the live socket. */
  subscribe: (channelId: string, lastSeq: number) => void;
  /** Advance the resume cursor (no socket traffic). */
  updateCursor: (channelId: string, lastSeq: number) => void;
  registerHandler: (channelId: string, handler: ChannelHandler) => () => void;
  /** C4: users typing right now (names, self excluded). */
  typingUsers: string[];
  /** C4: announce this user's typing state to the channel. */
  sendTyping: (channelId: string, on: boolean) => void;
  /** C6: jump-to-message request (notification click); nonce re-triggers it. */
  focusRequest?: { messageId: string; nonce: number } | null;
  /** C9: user ids flagged is_bot in the directory. */
  botIds?: ReadonlySet<string>;
  /** C12a: index (oldest-first) of the keyboard-highlighted row, or null. */
  activeIndex?: number | null;
  /** C12a: report the loaded window size + highlighted message up, so the
   * Shell's Enter/p/b actions can act on the right message. */
  onNavChange?: (nav: { count: number; active: Message | null }) => void;
  /** C12a: "open this message's thread" from the keyboard; nonce re-triggers. */
  threadRequest?: { messageId: string; nonce: number } | null;
}) {
  const { api, user } = useAuth();
  const isBot = (id: string) => botIds?.has(id) ?? false;
  const [messages, setMessages] = useState<Message[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [atBottom, setAtBottom] = useState(true);
  const [failed, setFailed] = useState<ReadonlySet<string>>(new Set());
  const [reloadNonce, setReloadNonce] = useState(0);
  // C4: the open thread pane (null = closed); replies are live-merged here.
  const [thread, setThread] = useState<ThreadState | null>(null);
  // C12a: the pane is playing its exit animation (150 ms) before unmount.
  const [threadClosing, setThreadClosing] = useState(false);
  // C8b: channel pins (strip above the list) + the collapsed state of it.
  const [pins, setPins] = useState<ChannelPin[]>([]);
  const [pinsOpen, setPinsOpen] = useState(true);
  /** C8b: the caller's saved items, keyed `${channel_id}:${message_id}`. */
  const [savedKeys, setSavedKeys] = useState<ReadonlySet<string>>(new Set());
  // C5: composer attachments (paperclip + drops on the list/composer).
  const attachments = useAttachments();
  const [dropActive, setDropActive] = useState(false);
  const oldestRef = useRef(0);
  /** C12a: newest seq at initial load — rows newer than this (and temp
   * rows, seq < 0) get the arrival animation; the initial page never does. */
  const initialNewestRef = useRef<number | null>(null);
  /** C12a: pending unmount of the closing thread pane. */
  const threadCloseTimerRef = useRef<number | null>(null);
  const olderGuard = useRef(false);
  /** C4: per-root reply count last seen (drives the unread-in-thread dot). */
  const threadSeenRef = useRef<Map<string, number>>(new Map());
  /** C4: the root currently being fetched (guards against stale page sets). */
  const threadOpenRef = useRef<string | null>(null);
  // C6: jump-to-message (notification bell / ?focus= query param).
  const listRef = useRef<VirtuosoHandle>(null);
  /** One-shot from the URL on mount; cleared as soon as it is consumed. */
  const [focusTarget, setFocusTarget] = useState<string | null>(
    () => new URLSearchParams(window.location.search).get("focus"),
  );
  const messagesRef = useRef<Message[]>(messages);
  messagesRef.current = messages;
  const hasMoreRef = useRef(hasMore);
  hasMoreRef.current = hasMore;

  // Initial load: newest page. `before` is exclusive, so SEQ_MAX means
  // "everything" — the server returns the latest PAGE_SIZE oldest-first.
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setLoadError(null);
    setMessages([]);
    setHasMore(false);
    oldestRef.current = 0;
    initialNewestRef.current = null;
    (async () => {
      try {
        const page = await api.messages(channel.id, { before: SEQ_MAX, limit: PAGE_SIZE });
        if (cancelled) return;
        // C12a: remember the newest seq BEFORE the render lands, so the
        // initial page renders as "not new" (no arrival animation).
        initialNewestRef.current =
          page.messages.length > 0 ? page.messages[page.messages.length - 1].seq : 0;
        setMessages(page.messages);
        setHasMore(page.next_before !== null);
        if (page.messages.length > 0) {
          oldestRef.current = page.messages[0].seq;
          // Subscribe with the snapshot's newest seq: the server replays
          // (newest, now], covering messages posted during the REST round
          // trip (the join-vs-snapshot race).
          subscribe(channel.id, page.messages[page.messages.length - 1].seq);
        } else {
          subscribe(channel.id, 0);
        }
      } catch (e) {
        if (!cancelled) {
          setLoadError(e instanceof ApiError ? e.message : "Could not load messages.");
        }
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [channel.id, api, subscribe, reloadNonce]);

  // C8b: channel pins — fetched on join and on manual reload (a pinned
  // message may have been deleted since, or vice versa). No WS push for
  // pins (deliberate v1 decision — see types.ts / pins.rs).
  useEffect(() => {
    let cancelled = false;
    setPins([]);
    api
      .listPins(channel.id)
      .then((v) => {
        if (!cancelled) setPins(v.pins);
      })
      .catch(() => {
        // non-fatal: the strip simply stays empty
      });
    return () => {
      cancelled = true;
    };
  }, [api, channel.id, reloadNonce]);

  // C8b: which messages the caller has saved (drives the filled bookmark).
  // One capped page of /me/saved (200 = the server max, all channels);
  // saves older than that window just render unfilled until they re-enter
  // it — the toggle stays correct either way (server is idempotent).
  useEffect(() => {
    let cancelled = false;
    setSavedKeys(new Set());
    api
      .listSaved({ limit: 200 })
      .then((page) => {
        if (cancelled) return;
        setSavedKeys(new Set(page.items.map((i) => `${i.channel.id}:${i.message.id}`)));
      })
      .catch(() => {
        // non-fatal: bookmarks just render unfilled
      });
    return () => {
      cancelled = true;
    };
  }, [api]);

  // Live WS frames + gap recovery for this channel.
  useEffect(() => {
    const unregister = registerHandler(channel.id, {
      onMessage: (env: WsFrame) => {
        const msg = env.body as Message | undefined;
        if (!msg || msg.channel_id !== channel.id) return;
        // Ephemeral frames never carry a message body, so seq here is the
        // real channel seq (seq path); update the resume cursor first.
        updateCursor(channel.id, msg.seq);
        if (msg.thread_root_id !== null) {
          // C4: a thread reply — the server's main list EXCLUDES these, so
          // never append to `messages`. Bump the root's chip count and feed
          // the open thread pane (if it's open on this root).
          const rootId = msg.thread_root_id;
          setMessages((list) =>
            list.map((m) =>
              m.id === rootId ? { ...m, thread_reply_count: m.thread_reply_count + 1 } : m,
            ),
          );
          setThread((t) =>
            t && t.rootId === rootId ? { ...t, replies: upsert(t.replies, msg) } : t,
          );
          return;
        }
        setMessages((list) => upsert(list, msg));
      },
      onGap: (lastSeq: number) => {
        // The ring can't cover the hole: REST-resume after lastSeq. One
        // page keeps a long disconnect bounded; live frames continue over
        // anything still missing (C4 can widen this to full paged refetch).
        void (async () => {
          try {
            const page = await api.messages(channel.id, { since: lastSeq, limit: PAGE_SIZE });
            if (page.messages.length > 0) {
              setMessages((list) => {
                let next = list;
                for (const m of page.messages) next = upsert(next, m);
                return next;
              });
              updateCursor(channel.id, page.messages[page.messages.length - 1].seq);
            }
          } catch {
            // transient REST failure: live frames keep flowing; a later
            // gap will retry
          }
        })();
      },
      // C4: ephemeral reaction event — reconcile the pills locally (both
      // the main list and the open thread pane). No seq involvement.
      onReaction: (env: WsFrame) => {
        const ev = env.body as ReactionEventBody | undefined;
        if (!ev?.message_id) return;
        setMessages((list) => list.map((m) => (m.id === ev.message_id ? applyReaction(m, ev) : m)));
        setThread((t) =>
          t && t.replies.some((r) => r.id === ev.message_id)
            ? { ...t, replies: t.replies.map((r) => (r.id === ev.message_id ? applyReaction(r, ev) : r)) }
            : t,
        );
      },
    });
    return unregister;
  }, [channel.id, api, registerHandler, updateCursor]);

  // Load older messages when the top of the list is reached.
  const loadOlder = useCallback(async () => {
    if (olderGuard.current || oldestRef.current <= 0) return;
    olderGuard.current = true;
    setLoadingOlder(true);
    try {
      const page = await api.messages(channel.id, {
        before: oldestRef.current,
        limit: PAGE_SIZE,
      });
      if (page.messages.length > 0) {
        oldestRef.current = page.messages[0].seq;
        setMessages((list) => [...page.messages, ...list]);
      }
      setHasMore(page.next_before !== null);
    } catch {
      // non-fatal: the user can scroll up again to retry
      setHasMore(true);
    } finally {
      olderGuard.current = false;
      setLoadingOlder(false);
    }
  }, [api, channel.id]);

  // C6: the ?focus= param is one-shot — capture it above (mount), then clean
  // the URL so a reload does not re-jump.
  useEffect(() => {
    const p = new URLSearchParams(window.location.search);
    if (p.has("focus")) {
      p.delete("focus");
      const qs = p.toString();
      window.history.replaceState(null, "", window.location.pathname + (qs ? `?${qs}` : ""));
    }
  }, []);

  const cleanFocusParam = useCallback(() => {
    const p = new URLSearchParams(window.location.search);
    if (p.has("focus")) {
      p.delete("focus");
      const qs = p.toString();
      window.history.replaceState(null, "", window.location.pathname + (qs ? `?${qs}` : ""));
    }
  }, []);

  // C6: a notification click while this channel is already open (no remount)
  // arrives as a focusRequest prop; route it into the same jump logic.
  useEffect(() => {
    if (focusRequest) setFocusTarget(focusRequest.messageId);
  }, [focusRequest]);

  // C12a: report the keyboard-navigation snapshot up to the Shell (window
  // size + highlighted message) so Enter/p/b act without the Shell keeping
  // a second copy of the message list.
  useEffect(() => {
    onNavChange?.({
      count: messages.length,
      active: activeIndex != null ? (messages[activeIndex] ?? null) : null,
    });
  }, [messages, activeIndex, onNavChange]);

  // C12a: keep the highlighted row on screen — scrollToIndex ONLY when the
  // new index has left the rendered range (Virtuoso reports it via
  // rangeChanged); 'auto' so a keyboard step never smooth-scrolls.
  const rangeRef = useRef<{ start: number; end: number } | null>(null);
  useEffect(() => {
    if (activeIndex == null) return;
    const r = rangeRef.current;
    if (!r) return;
    if (activeIndex < r.start || activeIndex > r.end) {
      listRef.current?.scrollToIndex({ index: activeIndex, align: "center", behavior: "auto" });
    }
  }, [activeIndex]);

  // C6: jump to the focused message — page backwards (bounded) until it is
  // inside the loaded window, then smooth-scroll to it.
  useEffect(() => {
    if (!focusTarget || loading) return;
    let cancelled = false;
    const done = () => {
      setFocusTarget(null);
      cleanFocusParam();
    };
    (async () => {
      let idx = messagesRef.current.findIndex((m) => m.id === focusTarget);
      if (idx < 0) {
        for (let page = 0; page < FOCUS_MAX_PAGES && hasMoreRef.current; page += 1) {
          if (cancelled) return;
          await loadOlder();
          idx = messagesRef.current.findIndex((m) => m.id === focusTarget);
          if (idx >= 0) break;
        }
      }
      if (cancelled) return;
      if (idx >= 0) {
        // A beat of delay lets the list finish laying out the new pages.
        window.setTimeout(() => {
          listRef.current?.scrollToIndex({ index: idx, align: "center", behavior: "smooth" });
        }, 60);
      }
      done();
    })();
    return () => {
      cancelled = true;
    };
  }, [focusTarget, loading, loadOlder, cleanFocusParam]);

  // Optimistic send: append a temp row, replace with the server's copy on
  // ack (the WS echo of the same message dedupes by id), mark failed on
  // error. C4 seam: retry affordance for failed sends.
  const send = useCallback(
    async (raw: string, fileIds: string[]) => {
      const body = raw.trim();
      if ((!body && fileIds.length === 0) || !user) return;
      const temp = tempId();
      const optimistic: Message = {
        id: temp,
        channel_id: channel.id,
        seq: -1,
        thread_root_id: null,
        user_id: user.id,
        body,
        created_at: new Date().toISOString(),
        thread_reply_count: 0,
        reactions: [],
        // C5: the finished attachments render immediately on the temp row.
        files: fileIds.map((id) => attachments.ready.find((f) => f.id === id)).filter(
          (f): f is NonNullable<typeof f> => f !== undefined,
        ),
      };
      setMessages((list) => [...list, optimistic]);
      try {
        const real = await api.postMessage(channel.id, body, undefined, fileIds);
        setMessages((list) => list.map((m) => (m.id === temp ? real : m)));
        setFailed((s) => {
          if (!s.has(temp)) return s;
          const next = new Set(s);
          next.delete(temp);
          return next;
        });
        updateCursor(channel.id, real.seq);
      } catch {
        setFailed((s) => new Set(s).add(temp));
      }
    },
    [api, attachments, channel.id, user, updateCursor],
  );

  // C4: open the thread pane on a root. Forward-pages until caught up
  // (bounded), so a long thread lands on its newest replies.
  const openThread = useCallback(
    async (root: Message) => {
      const rootId = root.id;
      // C12a: supersede a pending close (a fast open/close flicker must not
      // let the old timer kill the freshly opened pane).
      if (threadCloseTimerRef.current !== null) {
        window.clearTimeout(threadCloseTimerRef.current);
        threadCloseTimerRef.current = null;
      }
      setThreadClosing(false);
      threadSeenRef.current.set(rootId, root.thread_reply_count);
      threadOpenRef.current = rootId;
      setThread({ rootId, replies: [], loading: true, error: null });
      try {
        const replies: Message[] = [];
        let since: number | undefined;
        for (let page = 0; page < THREAD_MAX_PAGES; page += 1) {
          const cursor =
            since === undefined ? { limit: THREAD_PAGE_LIMIT } : { since, limit: THREAD_PAGE_LIMIT };
          const p = await api.threadReplies(channel.id, rootId, cursor);
          replies.push(...p.messages);
          if (p.next_since === null) break;
          since = p.next_since;
        }
        if (threadOpenRef.current !== rootId) return; // pane moved on
        setThread({ rootId, replies, loading: false, error: null });
      } catch (e) {
        if (threadOpenRef.current !== rootId) return;
        setThread({
          rootId,
          replies: [],
          loading: false,
          error: e instanceof ApiError ? e.message : "Could not load thread replies.",
        });
      }
    },
    [api, channel.id],
  );

  // C12a: keyboard "Enter on the highlighted message" opens its thread
  // (every main-list message is a root — replies live only in the pane).
  useEffect(() => {
    if (!threadRequest) return;
    const m = messagesRef.current.find((x) => x.id === threadRequest.messageId);
    if (m) void openThread(m);
  }, [threadRequest, openThread]);

  const closeThread = useCallback(() => {
    threadOpenRef.current = null;
    // C12a: animate the pane out (150 ms width/opacity), then unmount.
    setThreadClosing(true);
    if (threadCloseTimerRef.current !== null) window.clearTimeout(threadCloseTimerRef.current);
    threadCloseTimerRef.current = window.setTimeout(() => {
      threadCloseTimerRef.current = null;
      setThreadClosing(false);
      setThread(null);
    }, 160);
  }, []);

  // C12a: clear the pending pane unmount if this component unmounts first.
  useEffect(
    () => () => {
      if (threadCloseTimerRef.current !== null) window.clearTimeout(threadCloseTimerRef.current);
    },
    [],
  );

  // C4: reply inside the open thread — same optimistic send path as the
  // channel, just with a thread_root_id on the POST.
  const sendReply = useCallback(
    async (raw: string, fileIds: string[]) => {
      const body = raw.trim();
      const root = thread;
      if ((!body && fileIds.length === 0) || !user || !root || root.loading) return;
      const temp = tempId();
      const optimistic: Message = {
        id: temp,
        channel_id: channel.id,
        seq: -1,
        thread_root_id: root.rootId,
        user_id: user.id,
        body,
        created_at: new Date().toISOString(),
        thread_reply_count: 0,
        reactions: [],
        files: [],
      };
      setThread((t) => (t && t.rootId === root.rootId ? { ...t, replies: [...t.replies, optimistic] } : t));
      try {
        const real = await api.postMessage(channel.id, body, root.rootId, fileIds);
        setThread((t) =>
          t && t.rootId === root.rootId
            ? { ...t, replies: t.replies.map((m) => (m.id === temp ? real : m)) }
            : t,
        );
      } catch {
        // failed temp row stays in the pane (marked via the failed set)
        setFailed((s) => new Set(s).add(temp));
      }
    },
    [api, channel.id, thread, user],
  );

  // C4: optimistic reaction toggle. The server echoes the change as a WS
  // reaction event (idempotent reconcile via applyReaction); on failure
  // (e.g. the 50-distinct-emoji 409) we undo the optimistic move.
  const toggleReaction = useCallback(
    (m: Message, emoji: string) => {
      const me = user?.id;
      if (!me || m.seq < 0) return; // temp rows can't be reacted on yet
      const entry = (m.reactions ?? []).find((r) => r.emoji === emoji);
      const already = entry?.user_ids.includes(me) ?? false;
      const ev: ReactionEventBody = {
        message_id: m.id,
        emoji,
        user_id: me,
        changed: !already,
        count: already ? Math.max(0, (entry?.count ?? 1) - 1) : (entry?.count ?? 0) + 1,
      };
      setMessages((list) => list.map((x) => (x.id === m.id ? applyReaction(x, ev) : x)));
      setThread((t) =>
        t
          ? { ...t, replies: t.replies.map((x) => (x.id === m.id ? applyReaction(x, ev) : x)) }
          : t,
      );
      void api.toggleReaction(m.id, emoji).catch(() => {
        const undo: ReactionEventBody = { ...ev, changed: !ev.changed, count: ev.count + (ev.changed ? 1 : -1) };
        setMessages((list) => list.map((x) => (x.id === m.id ? applyReaction(x, undo) : x)));
        setThread((t) =>
          t
            ? { ...t, replies: t.replies.map((x) => (x.id === m.id ? applyReaction(x, undo) : x)) }
            : t,
        );
      });
    },
    [api, user],
  );

  // C8b: save (bookmark) toggle — optimistic against the local set, rolled
  // back on failure. The server is idempotent in both directions (200 vs
  // 201/204), so no reconciliation pass is needed after the round trip.
  const toggleSave = useCallback(
    (m: Message) => {
      if (m.seq < 0) return; // temp rows have no server id yet
      const key = `${channel.id}:${m.id}`;
      const wasSaved = savedKeys.has(key);
      const apply = (on: boolean) =>
        setSavedKeys((s) => {
          const next = new Set(s);
          if (on) next.add(key);
          else next.delete(key);
          return next;
        });
      apply(!wasSaved);
      const op = wasSaved
        ? api.unsaveMessage(channel.id, m.id)
        : api.saveMessage(channel.id, m.id);
      void op.catch(() => apply(wasSaved));
    },
    [api, channel.id, savedKeys],
  );

  // C8b: pin (admin) — rare and deliberate, so append only once the server
  // confirms (201 create; 200 when already pinned — dedupe either way).
  const pinMessage = useCallback(
    (m: Message) => {
      if (m.seq < 0) return;
      void api
        .pinMessage(channel.id, m.id)
        .then((pin) =>
          setPins((p) => (p.some((x) => x.message_id === pin.message_id) ? p : [...p, pin])),
        )
        .catch(() => {
          // transient: the button stays, the user can retry
        });
    },
    [api, channel.id],
  );

  // C8b: unpin (admin) — optimistic removal, restored on failure.
  const unpin = useCallback(
    (messageId: string) => {
      const prev = pins;
      setPins((p) => p.filter((x) => x.message_id !== messageId));
      api
        .unpinMessage(channel.id, messageId)
        .catch(() => setPins(prev));
    },
    [api, channel.id, pins],
  );

  if (loading) {
    return (
      <div className="flex flex-1 items-center justify-center bg-shell-900 text-sm text-ink-700">
        Loading messages…
      </div>
    );
  }

  if (loadError) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 bg-shell-900 px-6 text-center">
        <p className="text-sm text-danger-300">{loadError}</p>
        <button
          type="button"
          onClick={() => setReloadNonce((n) => n + 1)}
          className="rounded-lg border border-shell-600/60 bg-shell-800 px-3 py-1.5 text-xs text-ink-300 transition-colors hover:bg-shell-750"
        >
          Try again
        </button>
      </div>
    );
  }

  const activeChannelRoot = thread
    ? messages.find((m) => m.id === thread.rootId) ?? null
    : null;

  // C5: dropping files anywhere on the message list feeds the composer's
  // attachments (the composer area itself accepts drops too).
  const onListDragOver = (e: DragEvent) => {
    if (!e.dataTransfer.types.includes("Files")) return;
    e.preventDefault(); // accept the drop
    setDropActive(true);
  };
  const onListDragLeave = (e: DragEvent) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return; // still inside
    setDropActive(false);
  };
  const onListDrop = (e: DragEvent) => {
    if (!e.dataTransfer.types.includes("Files")) return;
    e.preventDefault();
    setDropActive(false);
    attachments.start(e.dataTransfer.files, api);
  };

  return (
    <div className="flex min-h-0 flex-1">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="flex min-h-0 flex-1 flex-col">
          {loadingOlder && (
            <div className="shrink-0 px-4 pt-3 text-xs text-ink-700">Loading older messages…</div>
          )}
          {/* C8b: the pinned strip — collapsible, above the message list.
              Clicking a row jumps to the message (pages back if needed);
              admins get an unpin per row. */}
          {pins.length > 0 && (
            <div className="shrink-0 border-b border-shell-600/30 bg-shell-850/80">
              <button
                type="button"
                onClick={() => setPinsOpen((o) => !o)}
                className="flex w-full items-center gap-2 px-4 py-2 text-left"
                title={pinsOpen ? "Collapse pinned" : "Expand pinned"}
              >
                <PinIcon className="h-3.5 w-3.5 shrink-0 text-brand-300" />
                <span className="text-xs font-semibold text-ink-300">
                  Pinned ({pins.length})
                </span>
                <ChevronIcon
                  className={`ml-auto h-3.5 w-3.5 shrink-0 text-ink-700 transition-transform ${
                    pinsOpen ? "" : "-rotate-90"
                  }`}
                />
              </button>
              {pinsOpen && (
                <ul className="max-h-40 overflow-y-auto px-1 pb-1.5">
                  {pins.map((p) => {
                    const m = messages.find((x) => x.id === p.message_id) ?? null;
                    return (
                      <li
                        key={p.message_id}
                        className="flex items-center gap-2 rounded-md px-2 py-1 transition-colors hover:bg-shell-800"
                      >
                        <button
                          type="button"
                          onClick={() => setFocusTarget(p.message_id)}
                          className="min-w-0 flex-1 text-left"
                          title="Jump to message"
                        >
                          <span className="block truncate text-xs text-ink-300">
                            {m ? (
                              <>
                                <span className="font-medium text-ink-200">
                                  {names.get(m.user_id) ?? "Unknown"}
                                </span>{" "}
                                —{" "}
                                {m.body.trim() === ""
                                  ? "(no text)"
                                  : m.body.replace(/\s+/g, " ").slice(0, 120)}
                              </>
                            ) : (
                              <span className="text-ink-700 italic">
                                older than the loaded window — click to load
                              </span>
                            )}
                          </span>
                        </button>
                        {user?.role === "admin" && (
                          <button
                            type="button"
                            onClick={() => void unpin(p.message_id)}
                            title="Unpin"
                            className="shrink-0 rounded p-1 text-ink-700 transition-colors hover:bg-shell-700 hover:text-danger-300"
                          >
                            <CloseIcon className="h-3.5 w-3.5" />
                          </button>
                        )}
                      </li>
                    );
                  })}
                </ul>
              )}
            </div>
          )}
          <div
            className="relative min-h-0 flex-1"
            onDragOver={onListDragOver}
            onDragLeave={onListDragLeave}
            onDrop={onListDrop}
          >
            {dropActive && (
              <div className="pointer-events-none absolute inset-2 z-10 flex items-center justify-center rounded-xl border-2 border-dashed border-brand-400/70 bg-shell-900/70">
                <span className="rounded-lg bg-shell-800 px-3 py-1.5 text-sm text-brand-300">
                  Drop files to attach
                </span>
              </div>
            )}
            <Virtuoso
              ref={listRef}
              style={{ height: "100%" }}
              data={messages}
              computeItemKey={(_, m) => m.id}
              itemContent={(i, m) => (
                <MessageRow
                  message={m}
                  authorName={names.get(m.user_id) ?? "Unknown"}
                  isMine={user?.id === m.user_id}
                  failed={failed.has(m.id)}
                  meId={user?.id ?? null}
                  onOpenThread={(root) => void openThread(root)}
                  onToggleReaction={toggleReaction}
                  threadUnread={
                    m.thread_reply_count > 0 &&
                    (threadSeenRef.current.get(m.id) ?? m.thread_reply_count) < m.thread_reply_count
                  }
                  // C8b: hover save + pin (pin rendered only for admins).
                  isAdmin={user?.role === "admin"}
                  saved={savedKeys.has(`${channel.id}:${m.id}`)}
                  onToggleSave={toggleSave}
                  onPin={pinMessage}
                  // C9: bot badge (bots post as ordinary channel messages).
                  isBot={isBot(m.user_id)}
                  // C12a: keyboard highlight + arrival animation (rows newer
                  // than the initial page, plus optimistic temp rows).
                  active={i === (activeIndex ?? -1)}
                  isNew={
                    m.seq < 0 ||
                    (initialNewestRef.current !== null && m.seq > initialNewestRef.current)
                  }
                />
              )}
              initialTopMostItemIndex={Math.max(0, messages.length - 1)}
              // C12a: track the rendered range so keyboard navigation only
              // scrolls when the highlighted row has left the viewport.
              rangeChanged={(r) => {
                rangeRef.current = { start: r.startIndex, end: r.endIndex };
              }}
              atBottomStateChange={setAtBottom}
              atBottomThreshold={8}
              followOutput={atBottom ? "auto" : false}
              startReached={hasMore ? () => void loadOlder() : undefined}
              increaseViewportBy={{ top: 300, bottom: 300 }}
            />
          </div>
        </div>
        {typingUsers.length > 0 && (
          <div className="shrink-0 px-4 pb-1 text-[11px] text-ink-700 italic">
            {typingUsers.slice(0, 3).join(", ")}
            {typingUsers.length > 3 ? ", …" : ""} {typingUsers.length > 1 ? "are" : "is"} typing…
          </div>
        )}
        <Composer
          onSend={(b, f) => void send(b, f)}
          disabled={!user}
          placeholder={`Message #${channel.name}`}
          onTyping={(on) => sendTyping(channel.id, on)}
          attachments={attachments}
          api={api}
          // C9: '/' drafts run as slash commands in this channel.
          channelId={channel.id}
        />
      </div>
      {thread && activeChannelRoot && (
        <ThreadPane
          channel={channel}
          root={activeChannelRoot}
          replies={thread.replies}
          loading={thread.loading}
          error={thread.error}
          names={names}
          failed={failed}
          onClose={closeThread}
          onSendReply={(b, f) => void sendReply(b, f)}
          onToggleReaction={toggleReaction}
          // C9: bot badge inside threads too.
          botIds={botIds}
          // C12a: the exit animation plays before this pane unmounts.
          closing={threadClosing}
        />
      )}
    </div>
  );
}
