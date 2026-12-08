/** API + WS shapes — mirrors crates/deck-server (auth_api.rs, messages.rs, ws.rs). */

export interface User {
  id: string;
  email: string;
  display_name: string;
  /** C6: 'admin' unlocks the /admin console (bootstrap + invites). */
  role: "member" | "admin";
  /** C6: a forced password change is pending (admin invites). */
  must_change_password: boolean;
  /** C9: true for bot identities (bots never have their own session, so
   * this is only ever seen on directory rows — the server defaults it). */
  is_bot?: boolean;
}

export interface DirectoryUser {
  id: string;
  display_name: string;
  /** C9: true = bot identity (web renders the BOT badge + slate avatar). */
  is_bot?: boolean;
}

export interface Channel {
  id: string;
  name: string;
  is_private: boolean;
  topic: string | null;
  /** null = company-wide channel (e.g. 'general'). */
  team_id: string | null;
  /** C4: newest message seq (0 if empty). Unread = last_message_seq - last_read_seq. */
  last_message_seq: number;
  /** C4: this user's read watermark (0 = never read). */
  last_read_seq: number;
  /** C4: server-computed unread count (capped at 100). */
  unread_count: number;
  /** C4: thread replies among the unread (badge hint). */
  thread_reply_count: number;
}

export interface Message {
  id: string;
  channel_id: string;
  seq: number;
  /** C4: thread anchor (replies point at their root; roots are null). */
  thread_root_id: string | null;
  user_id: string;
  body: string;
  /** RFC3339. */
  created_at: string;
  /** C4: replies in this message's thread (0 on reply rows). */
  thread_reply_count: number;
  /** C4: reactions grouped by emoji. */
  reactions: Reaction[];
  /** C5: attached files in display order (max 10). */
  files: FileAttachment[];
}

/** C5: an uploaded file attached to a message (mirrors files_api.rs). */
export interface FileAttachment {
  id: string;
  /** Display metadata only — the on-disk path is sha256-derived. */
  name: string;
  size: number;
  content_type: string;
  /** Server-relative; media URLs append ?access_token=*** */
  url: string;
}

/** C4: one reaction on a message (who reacted travels with it). */
export interface Reaction {
  emoji: string;
  count: number;
  user_ids: string[];
}

/** C4: REST answer to a reaction toggle/delete. */
export interface ReactionResult {
  changed: boolean;
  count: number;
}

export interface MessagePage {
  messages: Message[];
  /** Opaque cursor: pass back as `before` to page older. null = no more. */
  next_before: number | null;
}

/** C4: thread replies (oldest first, forward-paged by `since`). Root excluded. */
export interface ThreadPage {
  messages: Message[];
  /** Pass back as `since` to page newer. null = caught up. */
  next_since: number | null;
}

/** C4: ephemeral WS bodies (seq-less: never replayed, never persisted). */
export interface TypingBody {
  user_id: string;
  on: boolean;
}

export interface PresenceBody {
  user_id: string;
  online: boolean;
  online_count: number;
}

export interface ReactionEventBody {
  message_id: string;
  emoji: string;
  user_id: string;
  changed: boolean;
  count: number;
}

export interface TokenPair {
  access_token: string;
  refresh_token: string;
  user: User;
}

/** C7a: which login methods the server has enabled (GET /auth/sso/methods). */
export interface SsoMethods {
  /** Password login is always available. */
  password: boolean;
  /** OIDC SSO on (window.location = '/auth/oidc/start'). */
  oidc: boolean;
  /** LDAP/AD direct login on (POST /auth/ldap/login). */
  ldap: boolean;
}

// ── C6: notifications + settings + admin ──────────────────────────────────

/** C6: one notification row targeting this user (mention/here/all).
 * C8a: `request_update` rows point at a request, not a message. */
export interface NotificationItem {
  id: number;
  kind: "mention" | "here" | "all" | "request_update";
  channel_id: string;
  channel_name: string;
  /** NULL for 'request_update' rows. */
  message_id: string | null;
  /** Set only for 'request_update' rows: the card the row links to. */
  request_id: string | null;
  preview: string;
  sender_display_name: string;
  created_at: string;
  read_at: string | null;
}

export interface NotificationList {
  items: NotificationItem[];
  unread_total: number;
}

/** C6: user-lane WS notification body (user-scoped ephemeral, seq 0). */
export interface NotificationBody {
  notification_id: number;
  kind: "mention" | "here" | "all";
  message_id: string;
  channel_id: string;
  preview: string;
  sender_display_name: string;
}

/** C6: per-user settings. dnd times are strict HH:MM (null = off). */
export interface UserSettings {
  /** Manual DND override, epoch ms (null = none). */
  dnd_override_until: number | null;
  dnd_daily_start: string | null;
  dnd_daily_end: string | null;
  email_digest: boolean;
}

/** C6: per-channel notification level (channel_prefs). */
export type NotifyLevel = "always" | "mentions" | "never";

/** C6: admin user row (search + actions). */
export interface AdminUser {
  id: string;
  email: string;
  display_name: string;
  role: "member" | "admin";
  disabled_at: string | null;
  must_change_password: boolean;
  last_login_at: string | null;
  created_at: string;
  member_count: number;
  /** C9: bot identities appear in the admin user list (badged). */
  is_bot?: boolean;
}

export interface AdminTeam {
  id: string;
  name: string;
  member_count: number;
}

export interface CompanySettings {
  company_name: string;
  registration_open: boolean;
  max_upload_mb: number;
  /** C7b: message retention in days; null = keep forever (the default). */
  retention_days: number | null;
}

/** C7b: one audit_events row (admin viewer). */
export interface AuditEvent {
  id: number;
  /** RFC3339. */
  created_at: string;
  actor_id: string | null;
  actor_source: "user" | "system" | "scim" | "sso";
  /** Denormalized: set even when actor_id is null (e.g. failed logins). */
  actor_email: string | null;
  /** Closed vocabulary (see deck-server audit.rs AuditAction). */
  action: string;
  target_type: string | null;
  target_id: string | null;
  meta: Record<string, unknown>;
}

/** C7b: keyset page of audit rows (newest first). */
export interface AuditPage {
  items: AuditEvent[];
  /** Keyset cursor for the next (older) page. null = no more. */
  next_before_id: number | null;
}

// ── C8a: feature/bug request queue ─────────────────────────────────────────

/** The closed kind vocabulary (server CHECK). */
export type RequestKind = "feature" | "bug" | "question";
/** The board's five statuses, in board order; the last two are terminal. */
export type RequestStatus = "pending" | "accepted" | "in_progress" | "done" | "declined";

/** C8a: one backlog row as returned by /requests (list or detail). */
export interface RequestItem {
  id: string;
  title: string;
  body: string;
  kind: RequestKind;
  status: RequestStatus;
  assignee_id: string | null;
  assignee_name: string | null;
  /** Requester's email — internal directory data, shown on the card. */
  requester_email: string | null;
  created_at: string;
  updated_at: string;
  closed_at: string | null;
  close_reason: string | null;
  vote_count: number;
  /** Whether the bearer user has the single upvote on this request. */
  viewer_voted: boolean;
}

/** C8a: one board page (newest first; the board filters client-side). */
export interface RequestPage {
  items: RequestItem[];
  /** Keyset cursor for the next (older) page. null = no more. */
  next_before_id: string | null;
}

/** C8a: the toggle result (PATCH /requests/:id/vote). */
export interface RequestVoteResult {
  voted: boolean;
  vote_count: number;
}

/** C8a: user-lane request-queue event body (bell row + live board patch). */
export interface RequestUpdateBody {
  kind: "request_update";
  /** The request id the event is about. */
  id: string;
  /** The new status (the only thing that changes the card). */
  status: RequestStatus;
  requester_id: string;
  /** The bell row this event inserted (the client marks it read from the
   * frame alone when the user opens it). */
  notification_id: number;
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
  /** Only meaningful for the seq path (message/replay); ephemerals carry 0. */
  seq?: number;
  ts_ms?: number;
  /** gap frames: last seq the client reported, for REST refetch. */
  last_seq?: number;
  /** join_ok frames: user ids currently online in the channel. */
  online?: string[];
  /** message/replay frames: the message itself. */
  body?: unknown;
  /** error frames. */
  message?: string;
}

/** Server-side message length cap (messages.rs MAX_MESSAGE_LEN). */
export const MAX_MESSAGE_LEN = 40000;

/**
 * C5: client-side upload cap (DECK_MAX_UPLOAD_MB default, MiB). The server
 * enforces its own cap while streaming; this rejects oversized files before
 * any bytes are sent (visible error, zero I/O).
 */
export const MAX_UPLOAD_MB = 50;

// ── C8b: channel export + pins + saved items ──────────────────────────────
// No new WS envelopes for pins/bookmarks (deliberate, v1): both are
// low-frequency, local+API state — the acting client updates optimistically
// and the strip/list refetches on action. See deck-server pins.rs.

/** C8b: one channel pin (GET /channels/:id/pins). Carries NO message body —
 * the UI resolves the message with the focus jump, not a second fetch. */
export interface ChannelPin {
  message_id: string;
  created_by: string | null;
  /** RFC3339 (when it was pinned). */
  created_at: string;
}

export interface ChannelPinList {
  pins: ChannelPin[];
}

/** C8b: one saved (bookmarked) item — a message-lite plus its channel. */
export interface SavedItem {
  channel: { id: string; name: string; team_name: string | null };
  message: {
    id: string;
    body: string;
    author: string;
    /** RFC3339 (when the message was posted). */
    created_at: string;
    /** Attachment names only (preview; no bytes). */
    files: string[];
  };
  /** RFC3339 (when the user saved it). */
  saved_at: string;
}

/** C8b: keyset page of the caller's saved items (newest first). */
export interface SavedPage {
  items: SavedItem[];
  /** Opaque cursor for the next (older) page. null = no more. */
  next_before: string | null;
}

// ── C9: bots (identity + incoming webhook) + /remind slash ───────────────
// Bots are ordinary users flagged is_bot; they can never log in and act
// only through their one-time webhook token (see deck-server bots.rs).
// NO new WS frames: bot posts are normal channel 'message' envelopes.

/** C9: one row of GET /admin/bots. Carries NO token material. */
export interface BotRow {
  /** The token row's id (ULID) — what revoke takes. */
  id: string;
  name: string;
  bot_user: { id: string; display_name: string };
  /** RFC3339. */
  created_at: string;
  /** RFC3339; null = the token is live. */
  revoked_at: string | null;
}

export interface BotList {
  bots: BotRow[];
}

/** C9: POST /admin/bots — the plaintext token is returned ONCE. */
export interface BotCreated {
  bot: { id: string; name: string; bot_user_id: string };
  /** `deckbot_…` — copy it now; it is never shown again. */
  token: string;
}

/** C9: POST /channels/:id/commands (the /remind handler's success body). */
export interface CommandResult {
  ok: true;
  /** RFC3339 — when the reminder fires. */
  due_at: string;
  /** The reminder text as stored. */
  text: string;
}

// ── C11: voice huddles (LiveKit) ─────────────────────────────────────────

/** C11: GET /huddle/status — whether voice huddles are configured. */
export interface HuddleStatus {
  enabled: boolean;
  /** ws/wss URL the browser connects to (null when disabled). */
  livekit_url: string | null;
}

/** C11: POST /channels/:id/huddle/token — member-gated. */
export interface HuddleToken {
  /** Short-lived (1 h) LiveKit access token. */
  token: string;
  /** The LiveKit room name (`huddle_` + channel id). */
  room: string;
  /** ws/wss URL to connect to. */
  livekit_url: string;
}

// ── C12b: analytics (admin, read-only) ───────────────────────────────────

/** One row of AnalyticsOverview.top_channels_30d (top 10 by volume). */
export interface TopChannel {
  channel_id: string;
  message_count: number;
}

/**
 * Admin analytics overview (GET /admin/analytics/overview). Headline counts
 * over rolling UTC windows plus the top 10 channels by message volume in
 * the last 30 days. Read-only — the server writes no audit events for it.
 */
export interface AnalyticsOverview {
  messages_today: number;
  messages_7d: number;
  messages_30d: number;
  active_users_7d: number;
  active_users_30d: number;
  channels_total: number;
  channels_active_30d: number;
  new_users_30d: number;
  bots_total: number;
  requests_open: number;
  top_channels_30d: TopChannel[];
}

/** One day of AnalyticsActivity.series (zero-filled). */
export interface ActivityPoint {
  /** UTC calendar date, YYYY-MM-DD (no time part). */
  date: string;
  messages: number;
  users: number;
}

/** Daily activity over a 14/30/90-day UTC window (ascending, zero-filled). */
export interface AnalyticsActivity {
  days: number;
  series: ActivityPoint[];
}
