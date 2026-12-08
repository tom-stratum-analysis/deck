import {
  useEffect,
  useRef,
  useState,
  type DragEvent,
  type KeyboardEvent,
} from "react";
import { ApiError, type Api } from "../api";
import { MAX_MESSAGE_LEN } from "../types";
import { formatBytes } from "../util";
import { CloseIcon, DocIcon, PaperclipIcon, SendIcon } from "./icons";
import type { AttachmentManager, PendingAttachment } from "./useAttachments";

const TYPING_RESEND_MS = 1500;

/** C9: the ephemeral command status line (ok = reminder set, error = 400). */
type CmdStatus =
  | { kind: "ok"; dueAt: string; text: string }
  | { kind: "error"; message: string };

/** C9: 'in 15 min' style relative time for the confirmation line. */
function describeUntil(iso: string): string {
  const t = new Date(iso);
  const ms = t.getTime() - Date.now();
  if (Number.isNaN(t.getTime())) return "soon";
  if (ms <= 0) return "now";
  const m = Math.round(ms / 60_000);
  if (m < 60) return `in ${Math.max(1, m)} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return m % 60 ? `in ${h} h ${m % 60} min` : `in ${h} h`;
  const d = Math.floor(h / 24);
  return h % 24 ? `in ${d} d ${h % 24} h` : `in ${d} d`;
}

/** C9: truncate long reminder text for the confirmation line. */
function clip(text: string, n: number): string {
  const t = text.trim();
  return t.length > n ? `${t.slice(0, n - 1)}…` : t;
}

/** C5: one chip in the pending-attachment row above the composer. */
function AttachmentChip({
  item,
  onCancel,
  onRemove,
}: {
  item: PendingAttachment;
  onCancel: () => void;
  onRemove: () => void;
}) {
  const isError = item.phase === "error";
  return (
    <div
      title={isError ? `${item.name}: ${item.error}` : item.name}
      className={`flex max-w-[220px] min-w-0 items-center gap-1.5 rounded-md border px-2 py-1 ${
        isError ? "border-danger-400/50 bg-danger-900/20" : "border-shell-600/50 bg-shell-800"
      }`}
    >
      <DocIcon className={`h-4 w-4 shrink-0 ${isError ? "text-danger-400" : "text-ink-500"}`} />
      <span className="min-w-0 flex-1">
        <span
          className={`block truncate text-[11px] font-medium ${isError ? "text-danger-300" : "text-ink-200"}`}
        >
          {item.name}
        </span>
        <span className="block text-[10px] tabular-nums text-ink-700">
          {isError
            ? item.error
            : item.phase === "uploading"
              ? `${Math.round(item.progress * 100)}%`
              : formatBytes(item.size)}
        </span>
      </span>
      {item.phase === "uploading" && (
        <button
          type="button"
          onClick={onCancel}
          title="Cancel upload"
          aria-label={`Cancel upload of ${item.name}`}
          className="shrink-0 rounded p-0.5 text-ink-700 transition-colors hover:bg-shell-700 hover:text-ink-300"
        >
          <CloseIcon className="h-3 w-3" />
        </button>
      )}
      {item.phase === "error" && (
        <button
          type="button"
          onClick={onRemove}
          title="Dismiss"
          aria-label={`Dismiss ${item.name}`}
          className="shrink-0 rounded p-0.5 text-danger-400 transition-colors hover:bg-shell-700"
        >
          <CloseIcon className="h-3 w-3" />
        </button>
      )}
    </div>
  );
}

/**
 * Message composer: Enter sends, Shift+Enter inserts a newline, 40000-char
 * server cap enforced client-side with a visible counter near the limit.
 * C4: while the draft is non-empty it announces typing (throttled to one
 * frame per 1.5 s, re-announcing so the server-side 3 s decay never drops
 * a live typist) and clears it on send/empty/unmount.
 * C5: paperclip + drag-and-drop attach; uploads run in the background
 * (pending chips with progress above the textarea) and the send is gated
 * until every upload has finished. A file-only message (no text) is allowed.
 * C9: a draft starting with '/' (no attachments, channelId given) is routed
 * to POST /channels/:id/commands instead of sent as a message; the result
 * shows as a dismissible ephemeral line (no channel message is posted —
 * the server confirms silently to keep channels clean).
 */
export function Composer({
  onSend,
  disabled,
  placeholder,
  onTyping,
  attachments,
  api,
  channelId,
}: {
  onSend: (body: string, fileIds: string[]) => void;
  disabled: boolean;
  placeholder: string;
  /** C4: typing indicator hook (throttled here). */
  onTyping?: (on: boolean) => void;
  /** C5: pending attachments (owned by the caller — drops also feed it). */
  attachments?: AttachmentManager;
  /** C5: session Api instance that runs the uploads. */
  api?: Api;
  /** C9: when set, '/' drafts run as slash commands in this channel;
   * without it (e.g. the thread reply composer) they send as plain text. */
  channelId?: string;
}) {
  const [value, setValue] = useState("");
  const [dragOver, setDragOver] = useState(false);
  const [cmdStatus, setCmdStatus] = useState<CmdStatus | null>(null);
  const [cmdBusy, setCmdBusy] = useState(false);
  const taRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const typingOnRef = useRef(false);

  // C4: typing indicator lifecycle. Non-empty draft -> on (re-sent every
  // 1.5 s so the receiver's 3 s decay never expires a live typist); empty
  // draft or unmount -> off.
  useEffect(() => {
    if (!onTyping) return;
    const active = value.trim().length > 0 && !disabled;
    if (active) {
      if (!typingOnRef.current) {
        typingOnRef.current = true;
        onTyping(true);
      }
      const t = window.setInterval(() => onTyping(true), TYPING_RESEND_MS);
      return () => window.clearInterval(t);
    }
    if (typingOnRef.current) {
      typingOnRef.current = false;
      onTyping(false);
    }
  }, [value, disabled, onTyping]);

  const overLimit = value.length > MAX_MESSAGE_LEN;
  const nearLimit = value.length >= MAX_MESSAGE_LEN - 1000;
  // C5: send needs text OR finished attachments; uploads must be done
  // first (failed chips can be dismissed by the user).
  const readyCount = attachments?.ready.length ?? 0;
  const inFlight = attachments?.inFlight ?? 0;
  const canSend =
    !disabled && inFlight === 0 && (value.trim().length > 0 || readyCount > 0) && !overLimit;

  function sendDraft() {
    if (!canSend || !attachments) return;
    if (typingOnRef.current) {
      typingOnRef.current = false;
      onTyping?.(false); // the draft left: stop announcing immediately
    }
    // C9: a bare '/' line (no attachments) is a slash command, not a
    // message. The draft is kept on failure so the user can fix it.
    const trimmed = value.trim();
    if (trimmed.startsWith("/") && channelId && api) {
      setCmdBusy(true);
      setCmdStatus(null);
      api
        .runCommand(channelId, trimmed)
        .then((res) => {
          setCmdStatus({ kind: "ok", dueAt: res.due_at, text: res.text });
          setValue("");
          if (taRef.current) taRef.current.style.height = "auto";
        })
        .catch((e) => {
          // 400 carries the usage / unknown-command text from the server.
          setCmdStatus({
            kind: "error",
            message: e instanceof ApiError ? e.message : "Command failed.",
          });
        })
        .finally(() => setCmdBusy(false));
      return;
    }
    const fileIds = attachments.ready.map((f) => f.id);
    onSend(value, fileIds);
    setValue("");
    attachments.clear();
    if (taRef.current) taRef.current.style.height = "auto";
  }

  function onKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      sendDraft();
    }
  }

  // C5: drag-and-drop onto the composer area itself.
  function onDragOver(e: DragEvent) {
    if (!e.dataTransfer.types.includes("Files")) return;
    e.preventDefault(); // accept the drop
    setDragOver(true);
  }
  function onDragLeave(e: DragEvent) {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return; // still inside
    setDragOver(false);
  }
  function onDrop(e: DragEvent) {
    if (!e.dataTransfer.types.includes("Files")) return;
    e.preventDefault();
    setDragOver(false);
    if (attachments && api) attachments.start(e.dataTransfer.files, api);
  }

  // Auto-grow the textarea up to ~7 lines.
  function autosize() {
    const el = taRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 154)}px`;
  }

  return (
    <div
      className={`shrink-0 border-t border-shell-600/30 bg-shell-900 p-3 transition-colors ${
        dragOver ? "bg-shell-800/80" : ""
      }`}
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={onDrop}
    >
      {/* C9: ephemeral command status (reminder set / usage error) —
          dismissible, never posted to the channel. */}
      {cmdStatus && (
        <div
          className={`mb-2 flex items-start gap-2 rounded-lg border px-3 py-2 text-xs ${
            cmdStatus.kind === "ok"
              ? "border-brand-500/40 bg-brand-900/20 text-brand-200"
              : "border-danger-400/40 bg-danger-400/10 text-danger-300"
          }`}
        >
          <span className="min-w-0 flex-1 break-words">
            {cmdStatus.kind === "ok"
              ? `Reminder set for ${describeUntil(cmdStatus.dueAt)} (${clip(cmdStatus.text, 40)})`
              : cmdStatus.message}
          </span>
          <button
            type="button"
            onClick={() => setCmdStatus(null)}
            title="Dismiss"
            aria-label="Dismiss command status"
            className="shrink-0 rounded p-0.5 opacity-70 transition-opacity hover:opacity-100"
          >
            <CloseIcon className="h-3 w-3" />
          </button>
        </div>
      )}
      <div
        className={`rounded-xl border border-shell-600/50 bg-shell-800 transition-colors focus-within:border-brand-400/50 focus-within:ring-2 focus-within:ring-brand-400/20 ${
          dragOver ? "border-brand-400/70" : ""
        }`}
      >
        {/* C5: pending attachments (uploading / done / error chips). */}
        {attachments && attachments.items.length > 0 && (
          <div className="flex flex-wrap gap-1.5 px-3 pt-2.5">
            {attachments.items.map((it) => (
              <AttachmentChip
                key={it.key}
                item={it}
                onCancel={() => attachments.cancel(it.key)}
                onRemove={() => attachments.remove(it.key)}
              />
            ))}
          </div>
        )}
        <textarea
          ref={taRef}
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
            autosize();
          }}
          onKeyDown={onKeyDown}
          rows={1}
          disabled={disabled}
          placeholder={placeholder}
          aria-label="Message"
          className="block w-full resize-none bg-transparent px-3.5 pt-3 pb-1 text-sm leading-5 text-ink-100 outline-none placeholder:text-ink-700 disabled:opacity-50"
        />
        <div className="flex items-center justify-between px-2.5 pb-2">
          <div className="flex items-center gap-2">
            {attachments && api && (
              <>
                <button
                  type="button"
                  onClick={() => fileInputRef.current?.click()}
                  disabled={disabled || inFlight > 0}
                  title="Attach files"
                  aria-label="Attach files"
                  className="flex h-7 w-7 items-center justify-center rounded-md text-ink-500 transition-colors hover:bg-shell-700 hover:text-ink-300 disabled:cursor-not-allowed disabled:opacity-40"
                >
                  <PaperclipIcon className="h-4 w-4" />
                </button>
                <input
                  ref={fileInputRef}
                  type="file"
                  multiple
                  className="hidden"
                  aria-hidden="true"
                  tabIndex={-1}
                  onChange={(e) => {
                    if (e.target.files && e.target.files.length > 0) {
                      attachments.start(e.target.files, api);
                    }
                    e.target.value = ""; // allow re-selecting the same file
                  }}
                />
              </>
            )}
            <span
              className={`text-[11px] tabular-nums ${overLimit ? "font-semibold text-danger-400" : "text-ink-700"}`}
            >
              {nearLimit ? `${value.length.toLocaleString()} / ${MAX_MESSAGE_LEN.toLocaleString()}` : ""}
            </span>
          </div>
          <button
            type="button"
            onClick={sendDraft}
            disabled={!canSend || cmdBusy}
            title={
              cmdBusy
                ? "Running command…"
                : inFlight > 0
                  ? "Waiting for uploads to finish"
                  : readyCount > 0 && value.trim().length === 0
                    ? "Send (with files)"
                    : value.trim().startsWith("/") && channelId
                      ? "Run command (Enter)"
                      : "Send (Enter)"
            }
            aria-label="Send message"
            className="flex h-8 w-8 items-center justify-center rounded-lg bg-brand-500 text-shell-950 transition-colors hover:bg-brand-400 disabled:cursor-not-allowed disabled:opacity-40"
          >
            <SendIcon className="h-4 w-4" />
          </button>
        </div>
      </div>
      <p className="mt-1.5 px-1 text-[11px] text-ink-700">
        Enter to send · Shift+Enter for a new line
        {attachments ? " · drag & drop files to attach" : ""}
        {channelId ? " · /remind 15m <text> to set a reminder" : ""}
      </p>
    </div>
  );
}
