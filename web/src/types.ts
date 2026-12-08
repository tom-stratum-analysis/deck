/** API + WS shapes — mirrors crates/deck-server (auth_api.rs, messages.rs, ws.rs). */

export interface User {
  id: string;
  email: string;
  display_name: string;
}

export interface DirectoryUser {
  id: string;
  display_name: string;
}

export interface Channel {
  id: string;
  name: string;
  is_private: boolean;
  topic: string | null;
  /** null = company-wide channel (e.g. 'general'). */
  team_id: string | null;
}

export interface Message {
  id: string;
  channel_id: string;
  seq: number;
  /** C4: thread anchor — no thread UI yet. */
  thread_root_id: string | null;
  user_id: string;
  body: string;
  /** RFC3339. */
  created_at: string;
}

export interface MessagePage {
  messages: Message[];
  /** Opaque cursor: pass back as `before` to page older. null = no more. */
  next_before: number | null;
}

export interface TokenPair {
  access_token: string;
  refresh_token: string;
  user: User;
}

/**
 * Server -> client frames. Most frames are hub Envelopes
 * ({type, channel_id, seq, ts_ms, body}); control frames deviate
 * (gap carries last_seq, rate_limited/error carry almost nothing),
 * so everything except `type` is optional.
 */
export interface WsFrame {
  type: string;
  channel_id?: string;
  seq?: number;
  ts_ms?: number;
  /** gap frames: last seq the client reported, for REST refetch. */
  last_seq?: number;
  /** message/replay frames: the message itself. */
  body?: unknown;
  /** error frames. */
  message?: string;
}

/** Server-side message length cap (messages.rs MAX_MESSAGE_LEN). */
export const MAX_MESSAGE_LEN = 40000;
