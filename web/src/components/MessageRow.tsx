import type { Message } from "../types";
import { formatTime } from "../util";
import { Avatar } from "./Avatar";

/**
 * One message row: avatar initials, display name, time, body.
 * C4 seams: thread_root_id will render as a thread chip; reactions and
 * hover actions attach here.
 */
export function MessageRow({
  message,
  authorName,
  isMine,
  failed,
}: {
  message: Message;
  authorName: string;
  isMine: boolean;
  failed: boolean;
}) {
  return (
    <div className="flex gap-3 px-4 py-1.5 transition-colors hover:bg-shell-850/70">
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
      </div>
    </div>
  );
}
