import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { MAX_MESSAGE_LEN } from "../types";
import { SendIcon } from "./icons";

const TYPING_RESEND_MS = 1500;

/**
 * Message composer: Enter sends, Shift+Enter inserts a newline, 40000-char
 * server cap enforced client-side with a visible counter near the limit.
 * C4: while the draft is non-empty it announces typing (throttled to one
 * frame per 1.5 s, re-announcing so the server-side 3 s decay never drops
 * a live typist) and clears it on send/empty/unmount.
 */
export function Composer({
  onSend,
  disabled,
  placeholder,
  onTyping,
}: {
  onSend: (body: string) => void;
  disabled: boolean;
  placeholder: string;
  /** C4: typing indicator hook (throttled here). */
  onTyping?: (on: boolean) => void;
}) {
  const [value, setValue] = useState("");
  const taRef = useRef<HTMLTextAreaElement>(null);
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
  const canSend = !disabled && value.trim().length > 0 && !overLimit;

  function sendDraft() {
    if (!canSend) return;
    if (typingOnRef.current) {
      typingOnRef.current = false;
      onTyping?.(false); // the draft left: stop announcing immediately
    }
    onSend(value);
    setValue("");
  }

  function onKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      sendDraft();
    }
  }

  // Auto-grow the textarea up to ~7 lines.
  function autosize() {
    const el = taRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 154)}px`;
  }

  return (
    <div className="shrink-0 border-t border-shell-600/30 bg-shell-900 p-3">
      <div className="rounded-xl border border-shell-600/50 bg-shell-800 transition-colors focus-within:border-brand-400/50 focus-within:ring-2 focus-within:ring-brand-400/20">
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
          <span
            className={`text-[11px] tabular-nums ${overLimit ? "font-semibold text-danger-400" : "text-ink-700"}`}
          >
            {nearLimit ? `${value.length.toLocaleString()} / ${MAX_MESSAGE_LEN.toLocaleString()}` : ""}
          </span>
          <button
            type="button"
            onClick={sendDraft}
            disabled={!canSend}
            title="Send (Enter)"
            aria-label="Send message"
            className="flex h-8 w-8 items-center justify-center rounded-lg bg-brand-500 text-shell-950 transition-colors hover:bg-brand-400 disabled:cursor-not-allowed disabled:opacity-40"
          >
            <SendIcon className="h-4 w-4" />
          </button>
        </div>
      </div>
      <p className="mt-1.5 px-1 text-[11px] text-ink-700">
        Enter to send · Shift+Enter for a new line
      </p>
    </div>
  );
}
