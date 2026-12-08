import { useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { KEYBOARD_MAP, type KeyGroup } from "../keyboard";
import { CloseIcon } from "./icons";

/** Overlay section order (matches the KEYBOARD_MAP group values). */
const GROUPS: readonly KeyGroup[] = ["general", "views", "messages"];
const GROUP_LABEL: Record<KeyGroup, string> = {
  general: "General",
  views: "Views & channels",
  messages: "Messages (channel view)",
};

/**
 * C12a: the keyboard help overlay.
 *
 * Single source of truth: this dialog RENDERS KEYBOARD_MAP from keyboard.ts
 * — the same constant the Shell's global key handler follows. There is no
 * second hardcoded list; a shortcut added to the map appears here
 * automatically. Closes on ? / Escape / backdrop / the X button.
 *
 * The Shell's global handler is inert while an overlay is open (the
 * shouldHandleKeydown gate), so this overlay owns its own close keys via a
 * window listener of its own.
 */
export function KeyboardHelp({ open, onClose }: { open: boolean; onClose: () => void }) {
  const boxRef = useRef<HTMLDivElement>(null);

  // Focus: take it while open, give it back on close (mirrors the palette).
  useEffect(() => {
    if (!open) return;
    const prev = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    boxRef.current?.focus();
    return () => prev?.focus();
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" || e.key === "?") {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  return createPortal(
    <div className="fixed inset-0 z-[60] flex items-center justify-center px-4">
      <div
        className="deck-backdrop absolute inset-0 bg-shell-950/70"
        aria-hidden="true"
        onClick={onClose}
      />
      <div
        ref={boxRef}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-label="Keyboard shortcuts"
        className="deck-panel-in relative max-h-[80vh] w-full max-w-md overflow-y-auto rounded-xl border border-shell-600/60 bg-shell-900 p-4 shadow-2xl outline-none"
      >
        <div className="mb-3 flex items-center justify-between">
          <h2 className="text-sm font-semibold text-ink-100">Keyboard shortcuts</h2>
          <button
            type="button"
            onClick={onClose}
            title="Close (Esc)"
            aria-label="Close keyboard shortcuts"
            className="rounded-md p-1 text-ink-700 transition-colors hover:bg-shell-750 hover:text-ink-300"
          >
            <CloseIcon className="h-4 w-4" />
          </button>
        </div>
        {GROUPS.map((g) => {
          const rows = KEYBOARD_MAP.filter((b) => b.group === g);
          if (rows.length === 0) return null;
          return (
            <section key={g} className="mb-3 last:mb-0">
              <h3 className="mb-1 text-[10px] font-semibold tracking-wider text-ink-700 uppercase">
                {GROUP_LABEL[g]}
              </h3>
              <dl className="flex flex-col gap-1">
                {rows.map((b) => (
                  <div key={b.combo} className="flex items-center justify-between gap-3">
                    <dt className="shrink-0">
                      <kbd className="rounded border border-shell-600/60 bg-shell-800 px-1.5 py-0.5 font-sans text-[11px] font-medium text-ink-300">
                        {b.combo}
                      </kbd>
                    </dt>
                    <dd className="min-w-0 flex-1 truncate text-right text-xs text-ink-500" title={b.action}>
                      {b.action}
                    </dd>
                  </div>
                ))}
              </dl>
            </section>
          );
        })}
      </div>
    </div>,
    document.body,
  );
}
