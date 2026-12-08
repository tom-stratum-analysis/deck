import type { Message } from "../types";
import { formatTime } from "../util";
import { Avatar } from "./Avatar";
import { ThreadIcon } from "./icons";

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
}) {
  const reactions = message.reactions ?? [];
  const isRoot = message.thread_root_id === null;
  return (
    <div className="group relative flex gap-3 px-4 py-1.5 transition-colors hover:bg-shell-850/70">
      <Avatar id={message.user_id} name={authorName} />
      <div className="min-w-0 flex-1 pt-0.5">
        <div className="flex items-baseline gap-2">
          <span className={`truncate text-[13px] font-semibold ${isMine ? "text-brand-300" : "text-ink-100"}`}>
            {authorName}
          </span>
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
                  }`}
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
      </div>
    </div>
  );
}
