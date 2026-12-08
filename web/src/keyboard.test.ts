import { describe, expect, it } from "vitest";
import {
  G_IDLE,
  G_WINDOW_MS,
  KEYBOARD_MAP,
  rank,
  shouldHandleKeydown,
  stepGSequence,
} from "./keyboard";

describe("rank (palette query ranking)", () => {
  it("an empty query matches everything (score 100)", () => {
    expect(rank("", "anything")).toBe(100);
    expect(rank("   ", "general")).toBe(100); // whitespace trims to empty
  });

  it("a prefix scores 100", () => {
    expect(rank("gen", "general")).toBe(100);
  });

  it("matching is case-insensitive", () => {
    expect(rank("GEN", "general")).toBe(100);
    expect(rank("GeN", "General")).toBe(100);
  });

  it("a word-start (after a space) scores 70", () => {
    expect(rank("notes", "release notes")).toBe(70);
  });

  it("a word-start after punctuation or a digit scores 70", () => {
    expect(rank("v2", "api v2 status")).toBe(70);
    expect(rank("two", "channel #two")).toBe(70);
  });

  it("a mid-word substring scores 40", () => {
    // 'ann' sits at index 2 of 'channel', after the word char 'h'.
    expect(rank("ann", "channel")).toBe(40);
  });

  it("a non-matching query scores 0", () => {
    expect(rank("zzz", "general")).toBe(0);
  });

  it("unicode: non-ASCII letters act as word boundaries", () => {
    // 'ü' is not a \w char, so 'ber' counts as a word-start in 'über'.
    expect(rank("ber", "über chat")).toBe(70);
  });

  it("unicode: case-folding keeps prefix matching whole", () => {
    expect(rank("Ü", "über chat")).toBe(100); // "ü".startsWith("ü")
  });
});

describe("stepGSequence (g-then-X view navigation)", () => {
  it("a fresh 'g' arms the machine without acting", () => {
    const s = stepGSequence(G_IDLE, "g", 1000);
    expect(s.state).toEqual({ pending: true, at: 1000 });
    expect(s.action).toBeNull();
  });

  it.each([
    ["c", "channels"],
    ["r", "requests"],
    ["s", "saved"],
    ["a", "admin"],
  ] as const)("g then %s resolves to %s inside the window", (key, action) => {
    const armed = stepGSequence(G_IDLE, "g", 1000);
    const s = stepGSequence(armed.state, key, 1500);
    expect(s.action).toBe(action);
    expect(s.state).toEqual(G_IDLE);
  });

  it("exactly at the window edge the 'g' still resolves", () => {
    const armed = stepGSequence(G_IDLE, "g", 0);
    expect(stepGSequence(armed.state, "c", G_WINDOW_MS).action).toBe("channels");
  });

  it("past the window the 'g' expires and the key is ignored", () => {
    const armed = stepGSequence(G_IDLE, "g", 0);
    const s = stepGSequence(armed.state, "c", G_WINDOW_MS + 1);
    expect(s.action).toBeNull();
    expect(s.state).toEqual(G_IDLE);
  });

  it("an unrelated key cancels the pending 'g'", () => {
    const armed = stepGSequence(G_IDLE, "g", 1000);
    const s = stepGSequence(armed.state, "x", 1100);
    expect(s.action).toBeNull();
    expect(s.state).toEqual(G_IDLE);
    // And the cancelled 'g' cannot resolve afterwards:
    expect(stepGSequence(s.state, "c", 1200).action).toBeNull();
  });

  it("a second 'g' is ignored but re-arms with a fresh window", () => {
    const first = stepGSequence(G_IDLE, "g", 1000);
    const second = stepGSequence(first.state, "g", 1100);
    expect(second.action).toBeNull();
    expect(second.state).toEqual({ pending: true, at: 1100 });
    // The FRESH window (from the second g) now governs the follow-up key.
    const s = stepGSequence(second.state, "s", 1100 + G_WINDOW_MS - 1);
    expect(s.action).toBe("saved");
  });

  it("keys without a pending 'g' do nothing", () => {
    expect(stepGSequence(G_IDLE, "c", 1000).action).toBeNull();
    expect(stepGSequence(G_IDLE, "a", 1000).action).toBeNull();
  });

  it("is case-sensitive on purpose (the caller lowercases e.key)", () => {
    const armed = stepGSequence(G_IDLE, "g", 1000);
    expect(stepGSequence(armed.state, "C", 1100).action).toBeNull();
  });
});

describe("shouldHandleKeydown (global handler gate)", () => {
  const base = { tag: "BODY", isContentEditable: false, overlayOpen: false };

  it("handles keys coming from ordinary elements", () => {
    expect(shouldHandleKeydown(base)).toBe(true);
    expect(shouldHandleKeydown({ ...base, tag: "div" })).toBe(true);
    expect(shouldHandleKeydown({ ...base, tag: "BUTTON" })).toBe(true);
  });

  it("never fires while typing in an <input> (tag is case-insensitive)", () => {
    expect(shouldHandleKeydown({ ...base, tag: "INPUT" })).toBe(false);
    expect(shouldHandleKeydown({ ...base, tag: "input" })).toBe(false);
  });

  it("never fires while typing in a <textarea>", () => {
    expect(shouldHandleKeydown({ ...base, tag: "TEXTAREA" })).toBe(false);
  });

  it("never fires from a <select> (the native control owns its keys)", () => {
    expect(shouldHandleKeydown({ ...base, tag: "SELECT" })).toBe(false);
  });

  it("never fires from a contentEditable element", () => {
    expect(shouldHandleKeydown({ ...base, tag: "DIV", isContentEditable: true })).toBe(false);
  });

  it("never fires while an overlay (palette/help) or modal is open", () => {
    expect(shouldHandleKeydown({ ...base, overlayOpen: true })).toBe(false);
  });

  it("each blocking reason is independent", () => {
    expect(shouldHandleKeydown({ tag: "input", isContentEditable: false, overlayOpen: true })).toBe(
      false,
    );
    expect(shouldHandleKeydown({ tag: "BODY", isContentEditable: true, overlayOpen: false })).toBe(
      false,
    );
  });
});

describe("KEYBOARD_MAP (single source of truth)", () => {
  it("every entry has a non-empty combo, action, and a known group", () => {
    for (const b of KEYBOARD_MAP) {
      expect(b.combo.trim().length, `combo for ${JSON.stringify(b)}`).toBeGreaterThan(0);
      expect(b.action.trim().length, `action for ${b.combo}`).toBeGreaterThan(0);
      expect(["general", "views", "messages"]).toContain(b.group);
    }
  });

  it("exposes all nine Alt+1..Alt+9 channel jumps", () => {
    for (let n = 1; n <= 9; n += 1) {
      expect(
        KEYBOARD_MAP.some((b) => b.combo === `Alt+${n}`),
        `missing Alt+${n}`,
      ).toBe(true);
    }
  });

  it("exposes Ctrl+K, ?, and the four g+letter view shortcuts", () => {
    expect(KEYBOARD_MAP.some((b) => b.combo === "Ctrl+K")).toBe(true);
    expect(KEYBOARD_MAP.some((b) => b.combo === "?")).toBe(true);
    for (const combo of ["G then C", "G then R", "G then S", "G then A"]) {
      expect(KEYBOARD_MAP.some((b) => b.combo === combo), `missing ${combo}`).toBe(true);
    }
  });
});
