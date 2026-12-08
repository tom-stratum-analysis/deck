/**
 * Pure state machine for Deck's realtime client.
 *
 * The machine decides the next state + action for each protocol event; the
 * live client (client.ts) executes actions (open sockets, send frames,
 * sleep) and feeds events back. No timers, no sockets, no Math.random —
 * transitions are deterministic so unit tests can assert on them.
 *
 * Phases:
 *  - connecting: a socket is being established (initial or reconnect).
 *  - open:       connected; join/gap events handled live.
 *  - resuming:   connected; waiting for replay_done on one or more
 *                channels (resume requests were sent).
 *  - closed:     connection dead; a reconnect is scheduled.
 *
 * C11 note (decision): voice huddles add NO state or event to this
 * machine — audio rides LiveKit's own WebSocket/WebRTC connection
 * (HuddleModal.tsx), not Deck's WS lane, so there is nothing for the
 * client machine to model (same out-of-band posture as Web Push).
 */

export interface ChannelCursor {
  channelId: string;
  /** Last message seq seen for this channel; 0 = never seen any. */
  lastSeq: number;
}

export type State =
  | { phase: "connecting"; attempt: number }
  | { phase: "open"; attempt: number }
  | { phase: "resuming"; attempt: number; waiting: string[] }
  | { phase: "closed"; attempt: number };

export type Event =
  | { type: "open"; cursors: ChannelCursor[] }
  | { type: "join"; channelId: string; lastSeq: number }
  | { type: "replay"; channelId: string }
  | { type: "replay_done"; channelId: string }
  | { type: "gap"; channelId: string }
  | { type: "error" }
  | { type: "close" }
  // C4: ephemeral frames (typing/presence/reaction). They carry seq = 0,
  // are never replayed, and MUST NOT disturb the seq machinery — no state
  // change, no action, in every phase. A client's last-seen cursors are
  // advanced ONLY by seq-bearing frames (message/replay), which this
  // machine handles via the join/resume path above.
  // C6: 'notification' joins the set — the user-lane notification event is
  // user-scoped ephemeral (seq = 0) with the same no-op contract.
  // C8a: 'request_update' is another user-lane ephemeral (the request
  // board's live event) with the identical no-op contract.
  | {
      type: "ephemeral";
      channelId: string;
      kind: "typing" | "presence" | "reaction" | "notification" | "request_update";
    };

export type ClientFrame =
  | { type: "join"; channel_id: string }
  | { type: "resume"; channels: { channel_id: string; last_seq: number }[] };

export type Action =
  | { kind: "none" }
  | { kind: "send"; frames: ClientFrame[] }
  | { kind: "reconnect"; delayMs: number }
  | { kind: "refetch"; channelId: string };

export interface TransitionResult {
  state: State;
  action: Action;
}

export const BASE_BACKOFF_MS = 1000;
export const MAX_BACKOFF_MS = 30000;

/**
 * Deterministic exponential backoff: 1s, 2s, 4s, 8s, 16s, then capped at
 * 30s. `attempt` is the reconnect attempt number (1-based). The live client
 * adds jitter before actually sleeping, keeping randomness out of the
 * machine.
 */
export function backoffMs(attempt: number): number {
  const n = Math.max(0, attempt - 1);
  return Math.min(MAX_BACKOFF_MS, BASE_BACKOFF_MS * 2 ** n);
}

export function initialState(): State {
  return { phase: "connecting", attempt: 0 };
}

export function transition(state: State, event: Event): TransitionResult {
  // C4 ephemeral frames are pure no-ops for the connection state machine:
  // they do not consume seq, they never appear in replay, and they must
  // not advance cursors or alter the resume/backoff bookkeeping. Handled
  // once, for every phase, instead of scattered across the switch below.
  if (event.type === "ephemeral") {
    return { state, action: { kind: "none" } };
  }
  // A successful open always resets the backoff ladder and (re)sends
  // resume/join for every open channel the client reported. Channels with
  // history get one batched `resume`; fresh channels get `join` (the server
  // accepts both on a live connection).
  const onOpen = (cursors: ChannelCursor[]): TransitionResult => {
    const resume = cursors.filter((c) => c.lastSeq > 0);
    const joins = cursors.filter((c) => c.lastSeq === 0);
    const frames: ClientFrame[] = [
      ...(resume.length > 0
        ? [
            {
              type: "resume" as const,
              channels: resume.map((c) => ({ channel_id: c.channelId, last_seq: c.lastSeq })),
            },
          ]
        : []),
      ...joins.map((c) => ({ type: "join" as const, channel_id: c.channelId })),
    ];
    const next: State =
      resume.length > 0
        ? { phase: "resuming", attempt: 0, waiting: resume.map((c) => c.channelId) }
        : { phase: "open", attempt: 0 };
    return { state: next, action: frames.length > 0 ? { kind: "send", frames } : { kind: "none" } };
  };

  // A dead connection: count the attempt, schedule the backoff reconnect.
  const onClose = (): TransitionResult => {
    const attempt = state.attempt + 1;
    return {
      state: { phase: "closed", attempt },
      action: { kind: "reconnect", delayMs: backoffMs(attempt) },
    };
  };

  // Browsers fire `error` right before `close`; count the attempt here so
  // the pair never double-counts (a `close` on an already-closed state
  // re-issues the sleep without incrementing).
  const onError = (): TransitionResult => ({
    state: { phase: "closed", attempt: state.attempt + 1 },
    action: { kind: "none" },
  });

  switch (state.phase) {
    case "connecting": {
      if (event.type === "open") return onOpen(event.cursors);
      if (event.type === "error") return onError();
      if (event.type === "close") return onClose();
      return { state, action: { kind: "none" } };
    }
    case "open": {
      switch (event.type) {
        case "join":
          return {
            state,
            action: { kind: "send", frames: [{ type: "join", channel_id: event.channelId }] },
          };
        case "gap":
          // The live stream is still subscribed; the client REST-fetches
          // the missing window (since=lastSeq) and keeps going.
          return { state, action: { kind: "refetch", channelId: event.channelId } };
        case "error":
          return onError();
        case "close":
          return onClose();
        default:
          return { state, action: { kind: "none" } };
      }
    }
    case "resuming": {
      switch (event.type) {
        case "join": {
          // Joining mid-resume: resume the channel if we have history,
          // otherwise a plain join. Track history channels in `waiting`.
          const frame: ClientFrame =
            event.lastSeq > 0
              ? { type: "resume", channels: [{ channel_id: event.channelId, last_seq: event.lastSeq }] }
              : { type: "join", channel_id: event.channelId };
          const waiting =
            event.lastSeq > 0 && !state.waiting.includes(event.channelId)
              ? [...state.waiting, event.channelId]
              : state.waiting;
          return { state: { ...state, waiting }, action: { kind: "send", frames: [frame] } };
        }
        case "replay_done": {
          const waiting = state.waiting.filter((c) => c !== event.channelId);
          if (waiting.length === 0) {
            return { state: { phase: "open", attempt: state.attempt }, action: { kind: "none" } };
          }
          return { state: { ...state, waiting }, action: { kind: "none" } };
        }
        case "gap": {
          // Replay impossible for this channel: REST refetch, drop it from
          // the resume wait, finish once nothing is left.
          const waiting = state.waiting.filter((c) => c !== event.channelId);
          const next: State =
            waiting.length === 0
              ? { phase: "open", attempt: state.attempt }
              : { phase: "resuming", attempt: state.attempt, waiting };
          return { state: next, action: { kind: "refetch", channelId: event.channelId } };
        }
        case "error":
          return onError();
        case "close":
          return onClose();
        default:
          return { state, action: { kind: "none" } };
      }
    }
    case "closed": {
      switch (event.type) {
        case "open":
          return onOpen(event.cursors);
        case "error":
          // A reconnect socket is dying (browsers fire `error` right
          // before `close`): count the attempt here so each dead
          // connection climbs the ladder exactly once; the following
          // close re-issues the sleep without double-counting.
          return {
            state: { phase: "closed", attempt: state.attempt + 1 },
            action: { kind: "none" },
          };
        case "close":
          // The `error` before this close already counted the attempt —
          // re-issue the sleep without incrementing.
          return { state, action: { kind: "reconnect", delayMs: backoffMs(state.attempt) } };
        default:
          return { state, action: { kind: "none" } };
      }
    }
  }
}
