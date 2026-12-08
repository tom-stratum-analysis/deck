import type { WsFrame } from "../types";
import {
  initialState,
  transition,
  type ChannelCursor,
  type ClientFrame,
  type Event,
  type State,
} from "./machine";

export type WsPhase = State["phase"];

export interface DeckSocketCallbacks {
  /** A live `message` or `replay` frame (env.body is the message). */
  onMessage: (env: WsFrame) => void;
  /** The server ring can't cover the gap: REST-fetch since=lastSeq. */
  onGap: (channelId: string, lastSeq: number) => void;
  /** The server dropped our inbound frames: pace ourselves. */
  onRateLimited: () => void;
  /** Server protocol error frame (the connection continues). */
  onProtocolError?: (message: string) => void;
  /** Server closed us with 4401 (bad/revoked token): rotate + reconnect. */
  onUnauthenticated?: () => void;
  /** Phase changes (for the reconnect indicator). */
  onPhase?: (phase: WsPhase) => void;
}

export interface DeckSocketOptions {
  /** Returns the current access token (may rotate while running). */
  getAccessToken: () => string | null;
  /** Channels to (re)subscribe on (re)connect, with their last seen seqs. */
  getCursors: () => ChannelCursor[];
  callbacks: DeckSocketCallbacks;
  /** WS endpoint override (default: same origin, as proxied by Vite). */
  urlFor?: (token: string) => string;
}

/**
 * Live Deck WS client. Owns the socket, timers, and jitter; protocol
 * decisions come from the pure machine.
 */
export class DeckSocket {
  private ws: WebSocket | null = null;
  private machine: State = initialState();
  private timer: number | null = null;
  private stopped = true;

  constructor(private readonly opts: DeckSocketOptions) {}

  start(): void {
    this.stopped = false;
    this.openSocket();
  }

  stop(): void {
    this.stopped = true;
    this.clearTimer();
    this.detach();
    if (this.ws) {
      this.ws.close();
      this.ws = null;
    }
    this.machine = initialState();
  }

  /**
   * (Re)join a channel on the live connection (if one is up). If the socket
   * is down, nothing to do: the next `open` event carries the channel via
   * getCursors().
   */
  requestJoin(channelId: string, lastSeq: number): void {
    if (this.stopped) return;
    if (this.machine.phase === "open" || this.machine.phase === "resuming") {
      this.emit({ type: "join", channelId, lastSeq });
    }
  }

  /**
   * The access token rotated (401 recovery). A dead token can't be repaired
   * in place: drop the socket and reconnect immediately with the new one —
   * no backoff, this is a credential change, not a network failure.
   */
  setAccessToken(): void {
    if (this.stopped) return;
    this.clearTimer();
    this.detach();
    if (this.ws) {
      this.ws.close();
      this.ws = null;
    }
    this.machine = initialState();
    this.openSocket();
  }

  private openSocket(): void {
    if (this.stopped) return;
    this.clearTimer();
    const token = this.opts.getAccessToken();
    if (!token) return; // no session — the auth layer starts us
    const params = new URLSearchParams();
    params.set("access_token", token);
    const url = this.opts.urlFor?.(token) ?? `/ws?${params.toString()}`;
    const ws = new WebSocket(url);
    this.ws = ws;
    ws.onopen = () => {
      this.emit({ type: "open", cursors: this.opts.getCursors() });
    };
    ws.onmessage = (ev) => this.handleMessage(String(ev.data));
    ws.onerror = () => this.emit({ type: "error" });
    ws.onclose = (ev) => {
      if (ev.code === 4401) {
        this.opts.callbacks.onUnauthenticated?.();
        return;
      }
      this.emit({ type: "close" });
    };
  }

  private handleMessage(raw: string): void {
    let env: WsFrame;
    try {
      env = JSON.parse(raw) as WsFrame;
    } catch {
      return; // non-JSON frame — ignore
    }
    switch (env.type) {
      case "message":
        this.opts.callbacks.onMessage(env);
        break;
      case "replay":
        this.opts.callbacks.onMessage(env);
        if (env.channel_id) this.emit({ type: "replay", channelId: env.channel_id });
        break;
      case "replay_done":
        if (env.channel_id) this.emit({ type: "replay_done", channelId: env.channel_id });
        break;
      case "gap":
        if (env.channel_id) {
          this.opts.callbacks.onGap(env.channel_id, env.last_seq ?? 0);
          this.emit({ type: "gap", channelId: env.channel_id });
        }
        break;
      case "rate_limited":
        this.opts.callbacks.onRateLimited();
        break;
      case "error":
        this.opts.callbacks.onProtocolError?.(env.message ?? "protocol error");
        break;
      default:
        break; // join_ok / leave_ok / unknown: nothing to do in C3
    }
  }

  private emit(event: Event): void {
    const { state, action } = transition(this.machine, event);
    this.machine = state;
    this.opts.callbacks.onPhase?.(state.phase);
    switch (action.kind) {
      case "send":
        for (const frame of action.frames) this.sendFrame(frame);
        break;
      case "reconnect":
        this.scheduleReconnect(action.delayMs);
        break;
      case "refetch":
        break; // the client already got the gap via onGap
      case "none":
        break;
    }
  }

  private sendFrame(frame: ClientFrame): void {
    this.ws?.send(JSON.stringify(frame));
  }

  private scheduleReconnect(delayMs: number): void {
    this.clearTimer();
    // Jitter in [50%, 100%] of the deterministic delay: keeps retry storms
    // from aligning while the machine itself stays pure.
    const jittered = delayMs * (0.5 + Math.random() * 0.5);
    this.timer = window.setTimeout(() => this.openSocket(), jittered);
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      window.clearTimeout(this.timer);
      this.timer = null;
    }
  }

  private detach(): void {
    if (this.ws) {
      this.ws.onopen = null;
      this.ws.onmessage = null;
      this.ws.onerror = null;
      this.ws.onclose = null;
    }
  }
}
