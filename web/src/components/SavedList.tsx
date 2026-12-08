import { useCallback, useEffect, useState } from "react";
import { ApiError } from "../api";
import { useAuth } from "../auth";
import type { SavedItem } from "../types";
import { timeAgo } from "../util";
import { BookmarkIcon } from "./icons";

/** C8b: server-side page cap (mirrors list_saved's clamp). */
const PAGE_SIZE = 200;

/** Body preview: collapse whitespace, cut at 140 chars. */
function preview(body: string): string {
  const flat = body.replace(/\s+/g, " ").trim();
  return flat.length > 140 ? `${flat.slice(0, 140)}…` : flat;
}

/**
 * C8b: the Saved view — the caller's bookmarked messages, newest first,
 * keyset-paged. Each row opens the message in its channel (the Shell routes
 * it through the same ?focus= jump the notification bell uses). Unsave is
 * optimistic (row vanishes immediately, restored on failure). No WS push
 * (deliberate v1 decision — see types.ts / pins.rs).
 */
export function SavedList({
  onOpen,
}: {
  /** Open the message in its channel (channel id + message id). */
  onOpen: (channelId: string, messageId: string) => void;
}) {
  const { api } = useAuth();
  const [items, setItems] = useState<SavedItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [hasMore, setHasMore] = useState(false);
  const [cursor, setCursor] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  /** Item keys currently mid-unsave (optimistic; the row hides meanwhile). */
  const [pending, setPending] = useState<ReadonlySet<string>>(new Set());

  const load = useCallback(
    async (before: string | null) => {
      if (before === null) {
        setLoading(true);
        setError(null);
      } else {
        setLoadingMore(true);
      }
      try {
        const page = await api.listSaved({
          limit: PAGE_SIZE,
          ...(before ? { before } : {}),
        });
        setItems((prev) => (before === null ? page.items : [...prev, ...page.items]));
        setHasMore(page.next_before !== null);
        setCursor(page.next_before);
      } catch (e) {
        if (before === null) {
          setError(e instanceof ApiError ? e.message : "Could not load saved items.");
        }
        // Older-page failure: keep what we have; the button retries.
      } finally {
        setLoading(false);
        setLoadingMore(false);
      }
    },
    [api],
  );

  useEffect(() => {
    void load(null);
  }, [load]);

  const key = (it: SavedItem): string => `${it.channel.id}:${it.message.id}`;

  const unsave = useCallback(
    async (it: SavedItem) => {
      const k = key(it);
      // Optimistic: hide the row at once, restore it if the delete fails.
      setPending((s) => new Set(s).add(k));
      setItems((prev) => prev.filter((x) => key(x) !== k));
      try {
        await api.unsaveMessage(it.channel.id, it.message.id);
      } catch {
        setItems((prev) => (prev.some((x) => key(x) === k) ? prev : [it, ...prev]));
      } finally {
        setPending((s) => {
          if (!s.has(k)) return s;
          const next = new Set(s);
          next.delete(k);
          return next;
        });
      }
    },
    [api],
  );

  if (loading) {
    return (
      <div className="flex flex-1 items-center justify-center text-sm text-ink-700">
        Loading saved items…
      </div>
    );
  }

  if (error) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
        <p className="text-sm text-danger-300">{error}</p>
        <button
          type="button"
          onClick={() => void load(null)}
          className="rounded-lg border border-shell-600/60 bg-shell-800 px-3 py-1.5 text-xs text-ink-300 transition-colors hover:bg-shell-750"
        >
          Try again
        </button>
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 overflow-y-auto">
        {items.length === 0 ? (
          <div className="flex flex-col items-center justify-center gap-2 px-6 py-16 text-center">
            <BookmarkIcon className="h-8 w-8 text-ink-700" />
            <p className="text-sm font-medium text-ink-500">Nothing saved yet</p>
            <p className="text-xs text-ink-700">
              Hover a message and hit the bookmark to keep it here.
            </p>
          </div>
        ) : (
          <ul className="divide-y divide-shell-600/20">
            {items.map((it) => (
              <li key={key(it)} className="group flex items-start gap-3 px-4 py-3">
                <button
                  type="button"
                  onClick={() => onOpen(it.channel.id, it.message.id)}
                  className="min-w-0 flex-1 text-left"
                  title="Open in channel"
                >
                  <span className="flex flex-wrap items-baseline gap-x-2">
                    <span className="text-xs font-semibold text-brand-300">
                      #{it.channel.name}
                    </span>
                    {it.channel.team_name && (
                      <span className="text-[10px] tracking-wider text-ink-700 uppercase">
                        {it.channel.team_name}
                      </span>
                    )}
                    <span className="text-[11px] text-ink-700">{it.message.author}</span>
                    <span
                      className="ml-auto shrink-0 text-[11px] tabular-nums text-ink-700"
                      title={it.message.created_at}
                    >
                      {timeAgo(it.saved_at)}
                    </span>
                  </span>
                  <span className="mt-1 block text-sm leading-relaxed text-ink-300 group-hover:text-ink-200">
                    {it.message.body.trim() === "" ? <em className="text-ink-700">no text</em> : preview(it.message.body)}
                  </span>
                  {it.message.files.length > 0 && (
                    <span className="mt-1 block truncate text-[11px] text-ink-700">
                      📎 {it.message.files.join(", ")}
                    </span>
                  )}
                </button>
                <button
                  type="button"
                  disabled={pending.has(key(it))}
                  onClick={() => void unsave(it)}
                  title="Remove from saved"
                  className="mt-0.5 shrink-0 rounded-md p-1.5 text-ink-700 transition-colors hover:bg-shell-750 hover:text-danger-300 disabled:opacity-40"
                >
                  <BookmarkIcon className="h-4 w-4" />
                </button>
              </li>
            ))}
          </ul>
        )}
        {hasMore && items.length > 0 && (
          <div className="flex justify-center px-4 py-3">
            <button
              type="button"
              disabled={loadingMore}
              onClick={() => void load(cursor)}
              className="rounded-lg border border-shell-600/60 bg-shell-800 px-3 py-1.5 text-xs text-ink-300 transition-colors hover:bg-shell-750 disabled:opacity-50"
            >
              {loadingMore ? "Loading…" : "Load older"}
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
