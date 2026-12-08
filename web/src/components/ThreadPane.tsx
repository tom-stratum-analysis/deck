import { Virtuoso } from "react-virtuoso";
import { useAuth } from "../auth";
import type { Channel, Message } from "../types";
import { CloseIcon } from "./icons";
import { Composer } from "./Composer";
import { MessageRow } from "./MessageRow";
import { useAttachments } from "./useAttachments";

/**
 * C4: the right-side thread pane (Slack-style, ~420px). Header carries the
 * root message (clicking it closes the pane) and the reply count; replies
 * are a normal top-down Virtuoso list (the main list is bottom-anchored,
 * the thread reads chronologically). Live replies and reaction events are
 * merged in by the parent (ChannelView) — this component is a pure view of
 * the `replies` array plus a mini composer that reuses the normal send
 * path with a thread_root_id.
 */
export function ThreadPane({
  channel,
  root,
  replies,
  loading,
  error,
  names,
  failed,
  onClose,
  onSendReply,
  onToggleReaction,
  // C9: bot identities (BOT badge on root/reply rows).
  botIds,
  // C12a: the pane is animating out (150 ms) before it unmounts.
  closing = false,
}: {
  channel: Channel;
  /** The thread root (already in the parent's message list). */
  root: Message;
  /** Replies for this root, oldest first (live-merged by the parent). */
  replies: Message[];
  loading: boolean;
  error: string | null;
  names: ReadonlyMap<string, string>;
  /** Temp message ids whose optimistic send failed. */
  failed: ReadonlySet<string>;
  onClose: () => void;
  /** C5: body plus the ids of finished attachments to attach to the reply. */
  onSendReply: (body: string, fileIds: string[]) => void;
  onToggleReaction: (m: Message, emoji: string) => void;
  /** C9: user ids flagged is_bot in the directory. */
  botIds?: ReadonlySet<string>;
  /** C12a: true while the pane plays its close animation (unmount follows). */
  closing?: boolean;
}) {
  const { api, user } = useAuth();
  const rootName = names.get(root.user_id) ?? "Unknown";
  // C5: the thread's own pending attachments (its composer feeds them).
  const attachments = useAttachments();
  const isBot = (id: string) => botIds?.has(id) ?? false;

  return (
    // C12a: the pane animates in on mount and out on close (width + opacity,
    // 150 ms — see index.css). overflow-hidden keeps the width animation
    // from clipping content mid-expand.
    <aside
      className={`flex w-[420px] shrink-0 flex-col overflow-hidden border-l border-shell-600/30 bg-shell-850 ${
        closing ? "deck-thread-out" : "deck-thread-in"
      }`}
    >
      <div className="flex h-12 shrink-0 items-center gap-2 border-b border-shell-600/30 px-3">
        <h2 className="min-w-0 flex-1 truncate text-[13px] font-semibold tracking-wide text-ink-100">
          Thread
          <span className="ml-2 font-normal text-ink-700">
            {replies.length} {replies.length === 1 ? "reply" : "replies"}
          </span>
        </h2>
        <button
          type="button"
          onClick={onClose}
          title="Close thread (Esc)"
          aria-label="Close thread"
          className="rounded-md p-1.5 text-ink-700 transition-colors hover:bg-shell-750 hover:text-ink-300"
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      {/* Root message — clicking it closes the pane (Slack: back to channel). */}
      <div
        className="cursor-pointer border-b border-shell-600/30 bg-shell-900/40"
        onClick={onClose}
        title="Close thread"
      >
        <MessageRow
          message={root}
          authorName={rootName}
          isMine={user?.id === root.user_id}
          failed={false}
          meId={user?.id ?? null}
          onOpenThread={() => {
            /* re-opening the same thread is a no-op */
          }}
          onToggleReaction={onToggleReaction}
          isBot={isBot(root.user_id)}
        />
      </div>

      <div className="min-h-0 flex-1">
        {loading && (
          <div className="flex h-full items-center justify-center text-sm text-ink-700">
            Loading replies…
          </div>
        )}
        {!loading && error && (
          <div className="flex h-full items-center justify-center px-6 text-center text-sm text-danger-300">
            {error}
          </div>
        )}
        {!loading && !error && (
          <Virtuoso
            style={{ height: "100%" }}
            data={replies}
            computeItemKey={(_, m) => m.id}
            itemContent={(_, m) => (
              <MessageRow
                message={m}
                authorName={names.get(m.user_id) ?? "Unknown"}
                isMine={user?.id === m.user_id}
                failed={failed.has(m.id)}
                meId={user?.id ?? null}
                onOpenThread={() => {
                  /* replies have no thread of their own (flat, one level) */
                }}
                onToggleReaction={onToggleReaction}
                isBot={isBot(m.user_id)}
              />
            )}
            initialTopMostItemIndex={Math.max(0, replies.length - 1)}
            followOutput="auto"
            increaseViewportBy={{ top: 200, bottom: 200 }}
          />
        )}
      </div>

      <Composer
        onSend={onSendReply}
        disabled={!user || loading || Boolean(error)}
        placeholder={`Reply in #${channel.name} thread`}
        attachments={attachments}
        api={api}
      />
    </aside>
  );
}
