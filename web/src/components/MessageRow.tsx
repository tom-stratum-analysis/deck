import { useEffect, useRef, useState } from "react";
import type { FileAttachment, Message } from "../types";
import { useAuth } from "../auth";
import { formatBytes, formatTime } from "../util";
import { Avatar } from "./Avatar";
import { BookmarkIcon, DocIcon, PinIcon, ThreadIcon } from "./icons";

/** C4: hover quick-reaction bar (fixed set; an emoji picker is C8 polish). */
export const QUICK_REACTIONS = ["👍", "👏", "❤️", "👀", "🎉", "✅"];

/**
 * One message row: avatar initials, display name, time, body, C4 reaction
 * pills (filled = you reacted, click toggles), a hover quick-reaction bar,
 * and a thread chip with an unread-in-thread dot. Used both in the main
 * channel list and inside the thread pane.
 */
export function MessageRow({
  message,
  authorName,
  isMine,
  failed,
  meId,
  onOpenThread,
  onToggleReaction,
  threadUnread = false,
  // C8b: optional hover actions — the main channel list passes them, the
  // thread pane keeps its bar minimal (its rows still react/reply).
  isAdmin = false,
  saved = false,
  onToggleSave,
  onPin,
  // C9: bot identity (BOT chip next to the name, slate avatar).
  isBot = false,
  // C12a: keyboard navigation — this row is the active highlight.
  active = false,
  // C12a: message arrival — this row is newer than the view's initial load.
  isNew = false,
}: {
  message: Message;
  authorName: string;
  isMine: boolean;
  failed: boolean;
  /** Current user id (drives the reaction "filled" state). */
  meId: string | null;
  /** C4: open (or focus) this message's thread pane. */
  onOpenThread: (m: Message) => void;
  /** C4: toggle a reaction (optimistic; WS events reconcile). */
  onToggleReaction: (m: Message, emoji: string) => void;
  /** C4: new replies arrived since this row was last viewed. */
  threadUnread?: boolean;
  /** C8b: the caller may pin messages in this channel (admin). */
  isAdmin?: boolean;
  /** C8b: this message is in the caller's saved list (filled bookmark). */
  saved?: boolean;
  /** C8b: toggle the save (optimistic; the server is idempotent). */
  onToggleSave?: (m: Message) => void;
  /** C8b: pin this message to the channel (admin only). */
  onPin?: (m: Message) => void;
  /** C9: the author is a bot identity. */
  isBot?: boolean;
  /** C12a: keyboard message-navigation highlight (subtle outline). */
  active?: boolean;
  /** C12a: arrived after the view's initial load (play the arrival anim). */
  isNew?: boolean;
}) {
  const reactions = message.reactions ?? [];
  const isRoot = message.thread_root_id === null;
  const files = message.files ?? [];
  const { getAccessToken } = useAuth();

  // C12a: reaction pop — a pill whose count GREW since this row last
  // rendered (self-optimistic or someone else's WS event) scales 1.15->1
  // once (150 ms). The just-grown set is remembered for one animation
  // cycle, then cleared. First render has nothing to compare against, so
  // the initial page of rows never pops; removals don't pop.
  const [popped, setPopped] = useState<ReadonlySet<string>>(new Set());
  const prevReactionsRef = useRef<Map<string, number> | null>(null);
  useEffect(() => {
    const prev = prevReactionsRef.current;
    prevReactionsRef.current = new Map(reactions.map((r) => [r.emoji, r.count] as [string, number]));
    if (prev === null) return;
    const grew: string[] = [];
    for (const r of reactions) {
      const before = prev.get(r.emoji);
      if (before === undefined || r.count > before) grew.push(r.emoji);
    }
    if (grew.length === 0) return;
    setPopped((s) => new Set([...s, ...grew]));
    const t = window.setTimeout(() => {
      setPopped((s) => {
        const next = new Set(s);
        for (const e of grew) next.delete(e);
        return next;
      });
    }, 200);
    return () => window.clearTimeout(t);
  }, [reactions]);

  // C5: media URLs carry the session token as a query param (the same
  // credential the WS client sends — <img>/<a> tags cannot attach an
  // Authorization header). Bearer fetch is used for downloads instead,
  // which also gives us the original filename for a.download.
  function mediaUrl(f: FileAttachment): string {
    const t = getAccessToken();
    return t ? `${f.url}?access_token=${encodeURIComponent(t)}` : f.url;
  }

  async function downloadFile(f: FileAttachment): Promise<void> {
    // Bearer header on fetch (img src can't send headers); the blob lets
    // a.download honor the original file name.
    const t = getAccessToken();
    try {
      const res = await fetch(f.url, {
        headers: t ? { Authorization: `Bearer ${t}` } : undefined,
      });
      if (!res.ok) return;
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = f.name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch {
      // network failure: the user can retry the click
    }
  }

  return (
    <div
      className={`group relative flex gap-3 px-4 py-1.5 transition-colors hover:bg-shell-850/70 ${
        active ? "deck-row-active" : ""
      } ${isNew ? "deck-msg-new" : ""}`}
    >
      <Avatar id={message.user_id} name={authorName} isBot={isBot} />
      <div className="min-w-0 flex-1 pt-0.5">
        <div className="flex items-baseline gap-2">
          <span className={`truncate text-[13px] font-semibold ${isMine ? "text-brand-300" : "text-ink-100"}`}>
            {authorName}
          </span>
          {isBot && (
            // C9: the BOT chip — bots are company systems, never people.
            <span
              className="shrink-0 rounded border border-brand-500/40 bg-brand-900/40 px-1 py-px text-[9px] font-bold tracking-wider text-brand-300"
              title="Bot"
            >
              BOT
            </span>
          )}
          <span className="shrink-0 text-[11px] tabular-nums text-ink-700">
            {formatTime(message.created_at)}
          </span>
          {failed && <span className="shrink-0 text-[11px] font-medium text-danger-400">· failed to send</span>}
        </div>
        <p
          className={`whitespace-pre-wrap break-words text-sm leading-relaxed ${
            failed ? "text-ink-500 line-through decoration-danger-400/50" : "text-ink-300"
          }`}
        >
          {message.body}
        </p>
        {/* C5: attachments after the body — images inline (token in URL),
            everything else a compact chip that downloads via Bearer fetch. */}
        {files.length > 0 && (
          <div className="mt-1.5 flex flex-wrap gap-1.5">
            {files.map((f) =>
              f.content_type.startsWith("image/") ? (
                <a
                  key={f.id}
                  href={mediaUrl(f)}
                  target="_blank"
                  rel="noopener noreferrer"
                  title={`${f.name} — open full size`}
                  className="block"
                >
                  <img
                    src={mediaUrl(f)}
                    alt={f.name}
                    loading="lazy"
                    className="max-h-[300px] max-w-[320px] cursor-pointer rounded-lg border border-shell-600/40 object-cover"
                  />
                </a>
              ) : (
                <button
                  key={f.id}
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    void downloadFile(f);
                  }}
                  title={`Download ${f.name}`}
                  className="flex max-w-[280px] min-w-0 items-center gap-2 rounded-lg border border-shell-600/50 bg-shell-800 px-2.5 py-2 text-left transition-colors hover:border-brand-400/40 hover:bg-shell-750"
                >
                  <DocIcon className="h-5 w-5 shrink-0 text-ink-500" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-xs font-medium text-ink-200">{f.name}</span>
                    <span className="block text-[11px] tabular-nums text-ink-700">
                      {formatBytes(f.size)}
                    </span>
                  </span>
                </button>
              ),
            )}
          </div>
        )}
        {reactions.length > 0 && (
          <div className="mt-1 flex flex-wrap items-center gap-1">
            {reactions.map((r) => {
              const mine = meId !== null && r.user_ids.includes(meId);
              return (
                <button
                  key={r.emoji}
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    onToggleReaction(message, r.emoji);
                  }}
                  title={r.user_ids.length > 0 ? `Reactions: ${r.user_ids.join(", ")}` : undefined}
                  aria-pressed={mine}
                  className={`flex items-center gap-1 rounded-full border px-1.5 py-0.5 transition-colors ${
                    mine
                      ? "border-brand-400/60 bg-brand-900/50 text-brand-300"
                      : "border-shell-600/60 bg-shell-800 text-ink-500 hover:border-ink-700 hover:text-ink-300"
                  } ${popped.has(r.emoji) ? "deck-pop" : ""}`}
                >
                  <span className="text-[13px] leading-none">{r.emoji}</span>
                  <span className="text-[11px] tabular-nums">{r.count}</span>
                </button>
              );
            })}
          </div>
        )}
        {isRoot && message.thread_reply_count > 0 && (
          <div className="mt-1 flex items-center gap-1.5">
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onOpenThread(message);
              }}
              className="flex items-center gap-1.5 rounded-md text-[11px] font-medium text-brand-300 transition-colors hover:text-brand-400 hover:underline"
            >
              <ThreadIcon className="h-3.5 w-3.5" />
              {message.thread_reply_count} {message.thread_reply_count === 1 ? "reply" : "replies"}
            </button>
            {threadUnread && (
              <span
                className="h-1.5 w-1.5 shrink-0 rounded-full bg-brand-400"
                title="New replies in this thread"
              />
            )}
          </div>
        )}
      </div>
      {/* C4: hover quick-reaction bar (roots also get a reply-in-thread). */}
      <div className="absolute -top-3 right-4 z-10 hidden items-center gap-0.5 rounded-lg border border-shell-600/60 bg-shell-800 p-0.5 shadow-md group-hover:flex">
        {QUICK_REACTIONS.map((e) => (
          <button
            key={e}
            type="button"
            onClick={(ev) => {
              ev.stopPropagation();
              onToggleReaction(message, e);
            }}
            className="rounded-md px-1.5 py-0.5 text-[13px] leading-none transition-colors hover:bg-shell-700"
          >
            {e}
          </button>
        ))}
        {isRoot && (
          <button
            type="button"
            title="Reply in thread"
            onClick={(ev) => {
              ev.stopPropagation();
              onOpenThread(message);
            }}
            className="ml-0.5 flex items-center rounded-md px-1.5 py-0.5 text-ink-500 transition-colors hover:bg-shell-700 hover:text-ink-300"
          >
            <ThreadIcon className="h-3.5 w-3.5" />
          </button>
        )}
        {/* C8b: save (bookmark) — everyone; pin — admins only. Both are
            local+API state (no WS push), so the parent reconciles. */}
        <span className="mx-0.5 h-4 w-px bg-shell-600/60" />
        <button
          type="button"
          disabled={message.seq < 0}
          title={saved ? "Remove from saved" : "Save"}
          onClick={(ev) => {
            ev.stopPropagation();
            onToggleSave?.(message);
          }}
          className={`flex items-center rounded-md px-1.5 py-0.5 transition-colors hover:bg-shell-700 disabled:opacity-40 ${
            saved ? "text-brand-300" : "text-ink-500 hover:text-ink-300"
          }`}
        >
          <BookmarkIcon className="h-3.5 w-3.5" filled={saved} />
        </button>
        {isAdmin && (
          <button
            type="button"
            disabled={message.seq < 0}
            title="Pin to channel"
            onClick={(ev) => {
              ev.stopPropagation();
              onPin?.(message);
            }}
            className="flex items-center rounded-md px-1.5 py-0.5 text-ink-500 transition-colors hover:bg-shell-700 hover:text-ink-300 disabled:opacity-40"
          >
            <PinIcon className="h-3.5 w-3.5" />
          </button>
        )}
      </div>
    </div>
  );
}
