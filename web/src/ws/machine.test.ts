import { describe, expect, it } from "vitest";
import { backoffMs, initialState, transition, type State } from "./machine";

/** Drive the machine from a fresh connect with the given cursors. */
function openWith(...cursors: [string, number][]): State {
  return transition(initialState(), {
    type: "open",
    cursors: cursors.map(([channelId, lastSeq]) => ({ channelId, lastSeq })),
  }).state;
}

describe("backoffMs", () => {
  it("doubles from a 1s base up to the 30s cap", () => {
    expect(backoffMs(1)).toBe(1000);
    expect(backoffMs(2)).toBe(2000);
    expect(backoffMs(3)).toBe(4000);
    expect(backoffMs(5)).toBe(16000);
    expect(backoffMs(6)).toBe(30000);
    expect(backoffMs(99)).toBe(30000);
  });
});

describe("open + resume", () => {
  it("resumes channels with history and joins fresh channels", () => {
    const { state, action } = transition(initialState(), {
      type: "open",
      cursors: [
        { channelId: "a", lastSeq: 0 },
        { channelId: "b", lastSeq: 42 },
      ],
    });
    expect(state).toEqual({ phase: "resuming", attempt: 0, waiting: ["b"] });
    expect(action).toEqual({
      kind: "send",
      frames: [
        { type: "resume", channels: [{ channel_id: "b", last_seq: 42 }] },
        { type: "join", channel_id: "a" },
      ],
    });
  });

  it("returns to open only after the last replay_done", () => {
    const s = openWith(["a", 5], ["b", 7]);
    const mid = transition(s, { type: "replay_done", channelId: "a" });
    expect(mid.state).toEqual({ phase: "resuming", attempt: 0, waiting: ["b"] });
    const done = transition(mid.state, { type: "replay_done", channelId: "b" });
    expect(done.state).toEqual({ phase: "open", attempt: 0 });
    expect(done.action).toEqual({ kind: "none" });
  });

  it("joining mid-resume sends a resume for channels with history", () => {
    const s = openWith(["a", 5]);
    const { state, action } = transition(s, { type: "join", channelId: "b", lastSeq: 12 });
    expect(state).toEqual({ phase: "resuming", attempt: 0, waiting: ["a", "b"] });
    expect(action).toEqual({
      kind: "send",
      frames: [{ type: "resume", channels: [{ channel_id: "b", last_seq: 12 }] }],
    });
  });
});

describe("reconnect backoff", () => {
  it("climbs the ladder when reconnect attempts fail before open", () => {
    let { state, action } = transition(initialState(), { type: "close" });
    expect(state).toEqual({ phase: "closed", attempt: 1 });
    expect(action).toEqual({ kind: "reconnect", delayMs: 1000 });

    // The timer fires, a socket is created, but the connection fails
    // (error, then close — never `open`): the attempt is counted exactly
    // once, and the sleep is issued when close lands.
    ({ state, action } = transition(state, { type: "error" }));
    expect(state).toEqual({ phase: "closed", attempt: 2 });
    expect(action).toEqual({ kind: "none" });
    ({ state, action } = transition(state, { type: "close" }));
    expect(state).toEqual({ phase: "closed", attempt: 2 });
    expect(action).toEqual({ kind: "reconnect", delayMs: 2000 });
  });

  it("a successful open resets the backoff ladder", () => {
    let state = transition(initialState(), { type: "error" }).state; // closed, attempt 1
    state = transition(state, { type: "close" }).state; // closed, attempt 1 (no double count)
    state = transition(state, { type: "open", cursors: [] }).state; // open, attempt 0
    const { state: s, action } = transition(state, { type: "close" });
    expect(s).toEqual({ phase: "closed", attempt: 1 });
    expect(action).toEqual({ kind: "reconnect", delayMs: 1000 });
  });
});

describe("gap recovery", () => {
  it("gap drops the channel from the resume wait and asks for a REST refetch", () => {
    const s = openWith(["a", 5], ["b", 9]);
    const { state, action } = transition(s, { type: "gap", channelId: "b" });
    expect(state).toEqual({ phase: "resuming", attempt: 0, waiting: ["a"] });
    expect(action).toEqual({ kind: "refetch", channelId: "b" });
    const done = transition(state, { type: "replay_done", channelId: "a" });
    expect(done.state).toEqual({ phase: "open", attempt: 0 });
  });

  it("gap on an open channel only asks for a REST refetch", () => {
    const s = openWith(["a", 0]);
    const { state, action } = transition(s, { type: "gap", channelId: "a" });
    expect(state).toEqual({ phase: "open", attempt: 0 });
    expect(action).toEqual({ kind: "refetch", channelId: "a" });
  });
});

describe("C4/C6/C8a ephemeral events (typing/presence/reaction/notification/request_update)", () => {
  // Contract: ephemeral frames carry seq = 0, are never replayed, and must
  // never advance last_seq or disturb the resume/backoff machinery.
  // C6: 'notification' (user-lane) has the exact same no-op contract — the
  // client's notification UI is driven by the WS callback, not the machine.
  // C8a: 'request_update' (user-lane, the request board's live event) joins
  // the same no-op set.
  const kinds = ["typing", "presence", "reaction", "notification", "request_update"] as const;

  it.each(kinds)(
    "%s in open phase is a state-preserving no-op",
    (kind) => {
      const s = openWith(["a", 0]);
      const { state, action } = transition(s, { type: "ephemeral", channelId: "a", kind });
      expect(state).toBe(s); // identical reference: nothing touched
      expect(action).toEqual({ kind: "none" });
    },
  );

  it.each(kinds)(
    "%s mid-resume leaves the waiting list untouched",
    (kind) => {
      const s = openWith(["a", 5], ["b", 9]);
      const { state, action } = transition(s, { type: "ephemeral", channelId: "b", kind });
      expect(state).toEqual({ phase: "resuming", attempt: 0, waiting: ["a", "b"] });
      expect(action).toEqual({ kind: "none" });
    },
  );

  it.each(kinds)("%s in connecting phase is a no-op", (kind) => {
    const s = initialState();
    const { state, action } = transition(s, { type: "ephemeral", channelId: "a", kind });
    expect(state).toBe(s);
    expect(action).toEqual({ kind: "none" });
  });

  it.each(kinds)(
    "%s in closed phase does not reschedule or count a reconnect",
    (kind) => {
      const s = transition(initialState(), { type: "close" }).state; // attempt 1
      const { state, action } = transition(s, { type: "ephemeral", channelId: "a", kind });
      expect(state).toBe(s);
      expect(action).toEqual({ kind: "none" });
    },
  );

  it("ephemeral interleaving never breaks the resume completion path", () => {
    let s = openWith(["a", 5], ["b", 7]);
    // A burst of ephemerals between the two replay_dones...
    for (const kind of kinds) {
      let t = transition(s, { type: "ephemeral", channelId: "a", kind }).state;
      t = transition(t, { type: "ephemeral", channelId: "b", kind }).state;
      s = t;
    }
    // ...still completes exactly when the last replay_done lands.
    const mid = transition(s, { type: "replay_done", channelId: "a" });
    expect(mid.state).toEqual({ phase: "resuming", attempt: 0, waiting: ["b"] });
    const done = transition(mid.state, { type: "replay_done", channelId: "b" });
    expect(done.state).toEqual({ phase: "open", attempt: 0 });
    expect(done.action).toEqual({ kind: "none" });
  });
});
