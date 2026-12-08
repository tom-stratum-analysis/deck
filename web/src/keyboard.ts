/**
 * C12a: the client-side keyboard map — the single source of truth.
 *
 * KEYBOARD_MAP drives BOTH the global keydown handler in Shell.tsx (what
 * each combo does) and the help overlay (KeyboardHelp.tsx renders this
 * table directly). Adding a shortcut means adding an entry here FIRST,
 * then wiring the handler — the overlay can never drift from reality.
 *
 * Deliberate exclusions:
 *  - CmdOrCtrl+Shift+D is reserved by the Tauri shell for the desktop
 *    window toggle — never use that combo in the web.
 *  - The map is declarative only: the g+letter sequences are handled by
 *    stepGSequence below (a pure fn so its window/expiry logic is
 *    unit-testable), and the "should this keydown be handled at all" gate
 *    is shouldHandleKeydown (also pure, also unit-tested).
 */

export type KeyGroup = "general" | "views" | "messages";

export interface KeyboardBinding {
  /** Display combo, e.g. "Ctrl+K", "Alt+1", "G then C". */
  combo: string;
  /** What it does — the help overlay's right-hand column. */
  action: string;
  /** Overlay sectioning (rendered as sections, in group order). */
  group: KeyGroup;
}

export const KEYBOARD_MAP: readonly KeyboardBinding[] = [
  { combo: "Ctrl+K", action: "Command palette (Cmd+K on macOS)", group: "general" },
  { combo: "?", action: "Toggle this keyboard map", group: "general" },
  { combo: "Alt+1", action: "Jump to channel 1 (sidebar order)", group: "views" },
  { combo: "Alt+2", action: "Jump to channel 2 (sidebar order)", group: "views" },
  { combo: "Alt+3", action: "Jump to channel 3 (sidebar order)", group: "views" },
  { combo: "Alt+4", action: "Jump to channel 4 (sidebar order)", group: "views" },
  { combo: "Alt+5", action: "Jump to channel 5 (sidebar order)", group: "views" },
  { combo: "Alt+6", action: "Jump to channel 6 (sidebar order)", group: "views" },
  { combo: "Alt+7", action: "Jump to channel 7 (sidebar order)", group: "views" },
  { combo: "Alt+8", action: "Jump to channel 8 (sidebar order)", group: "views" },
  { combo: "Alt+9", action: "Jump to channel 9 (sidebar order)", group: "views" },
  { combo: "G then C", action: "Open the channels view", group: "views" },
  { combo: "G then R", action: "Open the requests view", group: "views" },
  { combo: "G then S", action: "Open the saved view", group: "views" },
  { combo: "G then A", action: "Open the admin view (admins only)", group: "views" },
  { combo: "↑", action: "Highlight the previous message (channel view)", group: "messages" },
  { combo: "↓", action: "Highlight the next message (channel view)", group: "messages" },
  { combo: "Enter", action: "Open the highlighted message's thread", group: "messages" },
  { combo: "P", action: "Pin the highlighted message (admins only)", group: "messages" },
  { combo: "B", action: "Save (bookmark) the highlighted message", group: "messages" },
];

/**
 * C12a: palette query ranking — pure (unit-tested in keyboard.test.ts).
 *
 * Scores one (query, label) pair, case-insensitive:
 *   100  the label starts with the query
 *    70  a word in the label starts with the query
 *    40  the query appears anywhere (substring)
 *     0  no match
 * An empty query "starts" every label -> 100, so an unfiltered palette
 * lists all items (the caller then applies the group/alpha tie-break).
 * A "word" starts at index 0 or after any non-word character; non-ASCII
 * letters count as boundaries (e.g. in "über" the "ber" is a word-start).
 */
export function rank(query: string, label: string): number {
  const q = query.trim().toLowerCase();
  const l = label.toLowerCase();
  if (q === "") return 100;
  const i = l.indexOf(q);
  if (i === 0) return 100;
  if (i > 0 && !/\w/.test(l.charAt(i - 1))) return 70;
  if (i >= 0) return 40;
  return 0;
}

export interface GSequenceState {
  /** Whether a 'g' is currently waiting for its partner key. */
  pending: boolean;
  /** Epoch ms when the pending 'g' was pressed. */
  at: number;
}

/** The machine's rest state (shared; never re-allocated per keypress). */
export const G_IDLE: GSequenceState = { pending: false, at: 0 };

/** The window between 'g' and its partner key (ms). */
export const G_WINDOW_MS = 1200;

export type GSequenceAction = "channels" | "requests" | "saved" | "admin";

export interface GSequenceStep {
  state: GSequenceState;
  /** The resolved view, or null when the keypress did nothing to the machine. */
  action: GSequenceAction | null;
}

/**
 * C12a: pure state machine for "g then X" view navigation (Slack-style).
 * `key` is e.key ALREADY LOWERCASED by the caller; `now` (epoch ms) is
 * INJECTED so expiry is unit-testable. A pending 'g' expires after
 * windowMs; an unrelated key cancels it; a second 'g' is ignored (it
 * re-arms the machine with a fresh window).
 */
export function stepGSequence(
  state: GSequenceState,
  key: string,
  now: number,
  windowMs: number = G_WINDOW_MS,
): GSequenceStep {
  if (key === "g") return { state: { pending: true, at: now }, action: null };
  if (!state.pending) return { state, action: null };
  if (now - state.at > windowMs) {
    // Expired: the 'g' is dead; this keypress is just an unrelated key.
    return { state: G_IDLE, action: null };
  }
  switch (key) {
    case "c":
      return { state: G_IDLE, action: "channels" };
    case "r":
      return { state: G_IDLE, action: "requests" };
    case "s":
      return { state: G_IDLE, action: "saved" };
    case "a":
      return { state: G_IDLE, action: "admin" };
    default:
      return { state: G_IDLE, action: null };
  }
}

export interface KeyHandlerContext {
  /** e.target.tagName (case-insensitive; the caller may pass it raw). */
  tag: string;
  /** e.target.isContentEditable (contentEditable divs count as typing). */
  isContentEditable: boolean;
  /** True while the palette/help overlay or a modal (settings/huddle) is
   * open — in that case an overlay owns the keyboard, not this handler. */
  overlayOpen: boolean;
}

/**
 * C12a: should the Shell's global handler process this keydown at all?
 *
 * Shortcuts never fire while the user is typing (input/textarea/select/
 * contentEditable) and never while an overlay owns the keyboard. Pure, so
 * unit-tested; Shell.tsx is the only call site.
 */
export function shouldHandleKeydown(ctx: KeyHandlerContext): boolean {
  const tag = ctx.tag.toUpperCase();
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return false;
  if (ctx.isContentEditable) return false;
  if (ctx.overlayOpen) return false;
  return true;
}
