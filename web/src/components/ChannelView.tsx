import { useCallback, useEffect, useRef, useState } from "react";
import { Virtuoso } from "react-virtuoso";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type { Channel, Message, WsFrame } from "../types";
import type { ChannelHandler } from "./Shell";
import { Composer } from "./Composer";
import { MessageRow } from "./MessageRow";

const PAGE_SIZE = 100;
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
}: {
  channel: Channel;
  /** user_id -> display_name (session-level directory). */
  names: ReadonlyMap<string, string>;
  /** Record the newest seq and (re)subscribe on the live socket. */
  subscribe: (channelId: string, lastSeq: number) => void;
  /** Advance the resume cursor (no socket traffic). */
  updateCursor: (channelId: string, lastSeq: number) => void;
  registerHandler: (channelId: string, handler: ChannelHandler) => () => void;
}) {
  const { api, user } = useAuth();
  const [messages, setMessages] = useState<Message[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [atBottom, setAtBottom] = useState(true);
  const [failed, setFailed] = useState<ReadonlySet<string>>(new Set());
  const [reloadNonce, setReloadNonce] = useState(0);
  const oldestRef = useRef(0);
  const olderGuard = useRef(false);

  // Initial load: newest page. `before` is exclusive, so SEQ_MAX means
  // "everything" — the server returns the latest PAGE_SIZE oldest-first.
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setLoadError(null);
    setMessages([]);
    setHasMore(false);
    oldestRef.current = 0;
    (async () => {
      try {
        const page = await api.messages(channel.id, { before: SEQ_MAX, limit: PAGE_SIZE });
        if (cancelled) return;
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

  // Live WS frames + gap recovery for this channel.
  useEffect(() => {
    const unregister = registerHandler(channel.id, {
      onMessage: (env: WsFrame) => {
        const msg = env.body as Message | undefined;
        if (!msg || msg.channel_id !== channel.id) return;
        setMessages((list) => upsert(list, msg));
        updateCursor(channel.id, msg.seq);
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

  // Optimistic send: append a temp row, replace with the server's copy on
  // ack (the WS echo of the same message dedupes by id), mark failed on
  // error. C4 seam: retry affordance for failed sends.
  const send = useCallback(
    async (raw: string) => {
      const body = raw.trim();
      if (!body || !user) return;
      const temp = tempId();
      const optimistic: Message = {
        id: temp,
        channel_id: channel.id,
        seq: -1,
        thread_root_id: null,
        user_id: user.id,
        body,
        created_at: new Date().toISOString(),
      };
      setMessages((list) => [...list, optimistic]);
      try {
        const real = await api.postMessage(channel.id, body);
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
    [api, channel.id, user, updateCursor],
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

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex min-h-0 flex-1 flex-col">
        {loadingOlder && (
          <div className="shrink-0 px-4 pt-3 text-xs text-ink-700">Loading older messages…</div>
        )}
        <div className="min-h-0 flex-1">
          <Virtuoso
            style={{ height: "100%" }}
            data={messages}
            computeItemKey={(_, m) => m.id}
            itemContent={(_, m) => (
              <MessageRow
                message={m}
                authorName={names.get(m.user_id) ?? "Unknown"}
                isMine={user?.id === m.user_id}
                failed={failed.has(m.id)}
              />
            )}
            initialTopMostItemIndex={Math.max(0, messages.length - 1)}
            atBottomStateChange={setAtBottom}
            atBottomThreshold={8}
            followOutput={atBottom ? "auto" : false}
            startReached={hasMore ? () => void loadOlder() : undefined}
            increaseViewportBy={{ top: 300, bottom: 300 }}
          />
        </div>
      </div>
      <Composer
        onSend={(b) => void send(b)}
        disabled={!user}
        placeholder={`Message #${channel.name}`}
      />
    </div>
  );
}
