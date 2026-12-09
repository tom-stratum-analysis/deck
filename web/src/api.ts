import type {
  AdminTeam,
  AdminUser,
  AnalyticsActivity,
  AnalyticsOverview,
  AuditPage,
  BotCreated,
  BotList,
  BotRow,
  Channel,
  ChannelPin,
  ChannelPinList,
  CommandResult,
  CompanySettings,
  DirectoryUser,
  FileAttachment,
  HuddleStatus,
  HuddleToken,
  Message,
  MessagePage,
  NotificationList,
  NotifyLevel,
  ReactionResult,
  RequestItem,
  RequestPage,
  RequestStatus,
  RequestVoteResult,
  SavedPage,
  SsoMethods,
  ThreadPage,
  TokenPair,
  User,
  UserSettings,
} from "./types";

/**
 * REST client for the deck API.
 *
 * Auth model: the access token lives in memory (the auth context hands this
 * class a getter); the rotating refresh token lives in localStorage. On any
 * 401 the token pair is rotated via POST /auth/refresh and the failed call
 * is retried exactly once.
 */

// localStorage trade-off: the refresh token is readable by any script on
// this origin (XSS). Accepted here because Deck is an internal tool on a
// trusted network and the server already sees all message plaintext; the
// mitigations are that refresh tokens are single-use and rotating — a
// stolen/replayed token revokes the whole session family server-side.
// Access tokens are never persisted.
const REFRESH_TOKEN_KEY="***";

export function loadRefreshToken(): string | null {
  try {
    return localStorage.getItem(REFRESH_TOKEN_KEY);
  } catch {
    return null; // storage unavailable (private mode) — boot with no session
  }
}

export function storeRefreshToken(token: string): void {
  try {
    localStorage.setItem(REFRESH_TOKEN_KEY, token);
  } catch {
    // best effort: session still works until the next reload
  }
}

export function clearRefreshToken(): void {
  try {
    localStorage.removeItem(REFRESH_TOKEN_KEY);
  } catch {
    // ignore
  }
}

export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
    this.name = "ApiError";
  }

  static async from(res: Response): Promise<ApiError> {
    let message = `${res.status} ${res.statusText}`.trim();
    try {
      const v = (await res.json()) as { error?: unknown };
      if (typeof v.error === "string" && v.error.length > 0) message = v.error;
    } catch {
      // non-JSON body — keep the status text
    }
    return new ApiError(res.status, message);
  }
}

export interface ApiHooks {
  /** Current access token (in memory), or null when logged out. */
  accessToken: () => string | null;
  /** Called after a successful rotation. */
  onRotated: (pair: TokenPair) => void;
  /** Called when a 401 could not be recovered (session is dead). */
  onSessionLost: () => void;
}

interface JsonInit extends RequestInit {
  json?: unknown;
}

export class Api {
  private readonly hooks: ApiHooks;
  private rotating: Promise<TokenPair> | null = null;

  constructor(hooks: ApiHooks) {
    this.hooks = hooks;
  }

  /** Core request: bearer auth, one 401-rotation retry, JSON in/out. */
  private async request<T>(
    path: string,
    init: JsonInit | undefined = undefined,
    retried = false,
  ): Promise<T> {
    const res = await this.raw(path, init, retried);
    return (await res.json()) as T;
  }

  /** C6: same 401 contract as `request`, but the response has no body (204). */
  private async requestVoid(
    path: string,
    init: JsonInit | undefined = undefined,
    retried = false,
  ): Promise<void> {
    await this.raw(path, init, retried);
  }

  /** Shared fetch path: bearer auth + one 401-rotation retry. */
  private async raw(
    path: string,
    init: JsonInit | undefined = undefined,
    retried = false,
  ): Promise<Response> {
    const headers = new Headers(init?.headers);
    const token = this.hooks.accessToken();
    if (token) headers.set("Authorization", `Bearer ${token}`);
    if (init?.json !== undefined && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    const res = await fetch(path, {
      ...init,
      headers,
      body: init?.json !== undefined ? JSON.stringify(init.json) : init?.body,
    });
    if (res.status === 401 && token && !retried) {
      try {
        await this.refresh();
      } catch {
        this.hooks.onSessionLost();
        throw new ApiError(401, "session expired");
      }
      return this.raw(path, init, true);
    }
    if (!res.ok) {
      if (res.status === 401) this.hooks.onSessionLost();
      throw await ApiError.from(res);
    }
    return res;
  }

  /**
   * Rotate using the stored refresh token. Concurrent callers share one
   * in-flight rotation (rotation is single-use — double-calling would
   * invalidate the session).
   */
  async refresh(): Promise<TokenPair> {
    if (!this.rotating) {
      this.rotating = (async () => {
        try {
          const refreshToken = loadRefreshToken();
          if (!refreshToken) throw new ApiError(401, "no refresh token stored");
          const pair = await this.request<TokenPair>(
            "/auth/refresh",
            { method: "POST", json: { refresh_token: refreshToken } },
            true, // the refresh call itself never retries
          );
          storeRefreshToken(pair.refresh_token);
          this.hooks.onRotated(pair);
          return pair;
        } finally {
          this.rotating = null;
        }
      })();
    }
    return this.rotating;
  }

  async me(): Promise<User> {
    return this.request<User>("/me");
  }

  async channels(): Promise<Channel[]> {
    const v = await this.request<{ channels: Channel[] }>("/channels");
    return v.channels;
  }

  async users(): Promise<DirectoryUser[]> {
    const v = await this.request<{ users: DirectoryUser[] }>("/users");
    return v.users;
  }

  /**
   * Paged messages, oldest-first.
   * `before` (exclusive) pages backwards; `since` (exclusive) is the
   * WS-gap recovery mode (server resumes after a gap with `last_seq`).
   */
  async messages(
    channelId: string,
    cursor: { since?: number; before?: number; limit?: number },
  ): Promise<MessagePage> {
    const params = new URLSearchParams();
    if (cursor.since !== undefined) params.set("since", String(cursor.since));
    if (cursor.before !== undefined) params.set("before", String(cursor.before));
    if (cursor.limit !== undefined) params.set("limit", String(cursor.limit));
    return this.request<MessagePage>(`/channels/${channelId}/messages?${params.toString()}`);
  }

  async postMessage(
    channelId: string,
    body: string,
    threadRootId?: string,
    /** C5: uploaded file ids to attach (display order). */
    fileIds?: string[],
  ): Promise<Message> {
    const v = await this.request<{ message: Message }>(`/channels/${channelId}/messages`, {
      method: "POST",
      json: {
        body,
        ...(threadRootId ? { thread_root_id: threadRootId } : {}),
        ...(fileIds && fileIds.length > 0 ? { file_ids: fileIds } : {}),
      },
    });
    return v.message;
  }

  /**
   * C5: multipart upload with byte-level progress. fetch() cannot report
   * upload progress, hence XMLHttpRequest — the same 401 contract as the
   * fetch path (rotate once, retry exactly once); `abort` cancels in flight.
   */
  uploadFile(
    file: File,
    onProgress: (fraction: number) => void,
  ): { promise: Promise<FileAttachment>; abort: () => void } {
    let current: XMLHttpRequest | null = null;
    const attempt = (token: string): Promise<FileAttachment> =>
      new Promise((resolve, reject) => {
        const fd = new FormData();
        // The server derives the on-disk path from the sha256; the `name`
        // part is display metadata only (sanitized server-side).
        fd.append("file", file, file.name);
        fd.append("name", file.name);
        if (file.type) fd.append("content_type", file.type);
        const x = new XMLHttpRequest();
        current = x;
        x.open("POST", "/files");
        x.setRequestHeader("Authorization", `Bearer ${token}`);
        x.upload.onprogress = (e) => {
          if (e.lengthComputable) onProgress(e.loaded / e.total);
        };
        x.onload = () => {
          if (x.status >= 200 && x.status < 300) {
            try {
              const v = JSON.parse(x.responseText) as { file: FileAttachment };
              resolve(v.file);
            } catch (err) {
              reject(err);
            }
          } else if (x.status === 401) {
            reject(new ApiError(401, "unauthorized"));
          } else {
            let msg = `upload failed (HTTP ${x.status})`;
            try {
              const v = JSON.parse(x.responseText) as { error?: unknown };
              if (typeof v.error === "string" && v.error.length > 0) msg = v.error;
            } catch {
              // non-JSON body — keep the status text
            }
            reject(new ApiError(x.status, msg));
          }
        };
        x.onerror = () => reject(new ApiError(0, "network error during upload"));
        x.onabort = () => reject(new ApiError(0, "upload cancelled"));
        x.send(fd);
      });
    const promise = (async (): Promise<FileAttachment> => {
      const token = this.hooks.accessToken();
      if (!token) throw new ApiError(401, "not signed in");
      try {
        return await attempt(token);
      } catch (err) {
        if (err instanceof ApiError && err.status === 401 && err.message === "unauthorized") {
          try {
            await this.refresh();
          } catch {
            this.hooks.onSessionLost();
            throw new ApiError(401, "session expired");
          }
          const fresh = this.hooks.accessToken();
          if (!fresh) throw new ApiError(401, "not signed in");
          return attempt(fresh);
        }
        throw err;
      }
    })();
    return {
      promise,
      abort: () => {
        current?.abort();
      },
    };
  }

  /**
   * C4: thread replies, oldest first, forward-paged. `since` (exclusive)
   * continues from the previous page's max seq. The root message itself is
   * NOT included — the caller already owns it.
   */
  async threadReplies(
    channelId: string,
    threadId: string,
    cursor: { since?: number; limit?: number },
  ): Promise<ThreadPage> {
    const params = new URLSearchParams();
    if (cursor.since !== undefined) params.set("since", String(cursor.since));
    if (cursor.limit !== undefined) params.set("limit", String(cursor.limit));
    const qs = params.toString();
    return this.request<ThreadPage>(`/channels/${channelId}/messages/${threadId}/replies${qs ? `?${qs}` : ""}`);
  }

  /**
   * C4: advance the read watermark (server-side monotonic — a lower seq is
   * accepted but never moves it backwards). Returns the stored watermark.
   */
  async markRead(channelId: string, lastReadSeq: number): Promise<number> {
    const v = await this.request<{ last_read_seq: number }>(`/channels/${channelId}/read`, {
      method: "POST",
      json: { last_read_seq: lastReadSeq },
    });
    return v.last_read_seq;
  }

  /**
   * C4: toggle a reaction (add, or remove when it is already the caller's).
   * 409 when the message has the 50-distinct-emoji cap and the toggle would
   * add a new emoji.
   */
  async toggleReaction(messageId: string, emoji: string): Promise<ReactionResult> {
    return this.request<ReactionResult>(`/messages/${messageId}/reactions`, {
      method: "POST",
      json: { emoji },
    });
  }

  /** C4: explicit reaction removal (no-op `changed:false` if not reacted). */
  async removeReaction(messageId: string, emoji: string): Promise<ReactionResult> {
    return this.request<ReactionResult>(`/messages/${messageId}/reactions`, {
      method: "DELETE",
      json: { emoji },
    });
  }

  // ── C6: notifications ──────────────────────────────────────────────────

  /**
   * C6: the user's notification inbox. `unread`: 'true' | 'false' | 'all'
   * (default 'all'); `limit` is capped at 100 server-side.
   */
  async listNotifications(
    opts: { unread?: "true" | "false" | "all"; limit?: number } = {},
  ): Promise<NotificationList> {
    const params = new URLSearchParams();
    params.set("unread", opts.unread ?? "all");
    if (opts.limit !== undefined) params.set("limit", String(opts.limit));
    return this.request<NotificationList>(`/me/notifications?${params.toString()}`);
  }

  /** C6: mark one or all notifications read (204, no body). */
  async markNotificationsRead(payload: { ids?: number[]; all?: boolean }): Promise<void> {
    const json: Record<string, unknown> = {};
    if (payload.ids && payload.ids.length > 0) json.ids = payload.ids;
    if (payload.all) json.all = true;
    await this.requestVoid("/me/notifications/read", { method: "POST", json });
  }

  /** C6: the user's DND / digest settings. */
  async getSettings(): Promise<UserSettings> {
    return this.request<UserSettings>("/me/settings");
  }

  /** C6: update settings (full object — omitted fields reset to null/false). */
  async updateSettings(s: UserSettings): Promise<UserSettings> {
    return this.request<UserSettings>("/me/settings", { method: "PUT", json: s });
  }

  // ── C10a: Web Push (VAPID) ─────────────────────────────────────────────
  // NOTE: these touch the out-of-band push channel only. The WebSocket
  // client (machine.ts) is deliberately NOT involved — no new WS envelope
  // exists; push reaches devices where no socket is open.

  /** C10a: the VAPID public key (base64url) the browser subscribes with.
   *  503 {error:'push disabled'} when the server has no VAPID key. */
  async getVapidPublicKey(): Promise<{ public_key: string }> {
    return this.request<{ public_key: string }>("/me/vapid-public-key");
  }

  /** C10a: store/rotate a push subscription (201; idempotent upsert — the
   *  server is the source of truth, the app stores nothing locally). */
  async putPushSubscription(sub: {
    endpoint: string;
    keys: { p256dh: string; auth: string };
  }): Promise<void> {
    await this.request("/me/push-subscription", { method: "PUT", json: sub });
  }

  /** C10a: drop a push subscription (204 when it existed; 200 when it was
   *  already gone — both are success; the browser unsubscribe races the
   *  server-side deletion, so callers must treat 2xx as done). */
  async deletePushSubscription(endpoint: string): Promise<void> {
    await this.requestVoid(
      `/me/push-subscription?endpoint=${encodeURIComponent(endpoint)}`,
      { method: "DELETE" },
    );
  }

  // ── C11: voice huddles (LiveKit) ───────────────────────────────────────
  // NOTE: voice is OUT-OF-BAND the same way Web Push is — audio flows
  // browser <-> LiveKit container directly (its own WebSocket + WebRTC),
  // so machine.ts / client.ts are deliberately NOT involved: no new Deck
  // WS envelope exists.

  /** C11: whether voice huddles are configured (drives the mic button). */
  async huddleStatus(): Promise<HuddleStatus> {
    return this.request<HuddleStatus>("/huddle/status");
  }

  /** C11: mint a short-lived LiveKit token for this channel's huddle room
   * (member-gated server-side). 503 {error:'voice disabled'} when voice
   * is unconfigured. */
  async huddleToken(channelId: string): Promise<HuddleToken> {
    return this.request<HuddleToken>(`/channels/${channelId}/huddle/token`, {
      method: "POST",
    });
  }

  /** C6: the caller's effective level for a channel (default 'always'). */
  async getChannelNotify(channelId: string): Promise<NotifyLevel> {
    const v = await this.request<{ level: NotifyLevel }>(`/channels/${channelId}/notify`);
    return v.level;
  }

  /** C6: set the caller's notification level for a channel. */
  async setChannelNotify(channelId: string, level: NotifyLevel): Promise<void> {
    await this.request<{ level: NotifyLevel }>(`/channels/${channelId}/notify`, {
      method: "PUT",
      json: { level },
    });
  }

  /**
   * C6: forced password change. Returns a fresh token pair — ALL other
   * sessions are invalidated server-side, so this pair is adopted locally.
   */
  async changePassword(current_password: string, new_password: string): Promise<TokenPair> {
    return this.request<TokenPair>("/me/password", {
      method: "POST",
      json: { current_password, new_password },
    });
  }

  // ── C6: channel join / leave ───────────────────────────────────────────

  /** C6: join a channel (204). Membership is the only check — every user is
   * a company member. */
  async joinChannel(channelId: string): Promise<void> {
    await this.requestVoid(`/channels/${channelId}/join`, { method: "POST" });
  }

  /** C6: leave a channel (204). Company-wide channels are 409. */
  async leaveChannel(channelId: string): Promise<void> {
    await this.requestVoid(`/channels/${channelId}/leave`, { method: "POST" });
  }

  // ── C8a: feature/bug request queue ───────────────────────────────────────

  /**
   * C8a: the visible backlog (any member). One call, newest first — the
   * board's columns and chips filter client-side — so `params` is usually
   * just the `limit` (server-capped at 200).
   */
  async listRequests(
    params: { status?: string; kind?: string; limit?: number; before_id?: string } = {},
  ): Promise<RequestPage> {
    const q = new URLSearchParams();
    if (params.status) q.set("status", params.status);
    if (params.kind) q.set("kind", params.kind);
    if (params.limit !== undefined) q.set("limit", String(params.limit));
    if (params.before_id) q.set("before_id", params.before_id);
    const qs = q.toString();
    return this.request<RequestPage>(`/requests${qs ? `?${qs}` : ""}`);
  }

  /** C8a: a member files a request (400 invalid, 409 at the 5-open cap). */
  async createRequest(body: { title: string; body?: string; kind?: string }): Promise<RequestItem> {
    return this.request<RequestItem>("/requests", { method: "POST", json: body });
  }

  /** C8a: one request (404 unknown). */
  async getRequest(id: string): Promise<RequestItem> {
    return this.request<RequestItem>(`/requests/${id}`);
  }

  /** C8a: toggle the caller's single upvote (one vote per user). */
  async toggleRequestVote(id: string): Promise<RequestVoteResult> {
    return this.request<RequestVoteResult>(`/requests/${id}/vote`, { method: "PATCH" });
  }

  /** C8a: admin triage — status transition + optional assignee/close reason.
   * 409 once the request is terminal (done/declined can't be moved). */
  async triageRequest(
    id: string,
    body: { status: RequestStatus; assignee_id?: string | null; close_reason?: string | null },
  ): Promise<RequestItem> {
    return this.request<RequestItem>(`/requests/${id}`, { method: "PATCH", json: body });
  }

  // ── C8b: channel export + pins + saved items ───────────────────────────

  /**
   * C8b: download the channel's full history (JSON or Markdown). The
   * server answers with a Content-Disposition attachment, so the caller
   * resolves the Blob and drops it into a download link (same contract as
   * the audit CSV path). Member-gated server-side.
   */
  async channelExport(channelId: string, format: "json" | "markdown"): Promise<Blob> {
    const res = await this.raw(`/channels/${channelId}/export?format=${format}`);
    return res.blob();
  }

  /** C8b: the channel's pins (members; no message bodies). */
  async listPins(channelId: string): Promise<ChannelPinList> {
    return this.request<ChannelPinList>(`/channels/${channelId}/pins`);
  }

  /** C8b: pin a message (admin). 201 on create; 200 (same body) idempotent. */
  async pinMessage(channelId: string, messageId: string): Promise<ChannelPin> {
    return this.request<ChannelPin>(`/channels/${channelId}/pins/${messageId}`, { method: "POST" });
  }

  /** C8b: unpin a message (admin). 204; 404 when not pinned. */
  async unpinMessage(channelId: string, messageId: string): Promise<void> {
    await this.requestVoid(`/channels/${channelId}/pins/${messageId}`, { method: "DELETE" });
  }

  /** C8b: save a message to the caller's list. 201 on create; 200 idempotent. */
  async saveMessage(channelId: string, messageId: string): Promise<void> {
    await this.raw(`/me/bookmarks`, {
      method: "POST",
      json: { channel_id: channelId, message_id: messageId },
    });
  }

  /** C8b: remove a saved item. 204; 404 when not saved. */
  async unsaveMessage(channelId: string, messageId: string): Promise<void> {
    const q = new URLSearchParams({ channel_id: channelId, message_id: messageId });
    await this.requestVoid(`/me/bookmarks?${q.toString()}`, { method: "DELETE" });
  }

  /** C8b: the caller's saved items, newest first, keyset-paged. */
  async listSaved(opts: { limit?: number; before?: string } = {}): Promise<SavedPage> {
    const q = new URLSearchParams();
    if (opts.limit !== undefined) q.set("limit", String(opts.limit));
    if (opts.before) q.set("before", opts.before);
    const qs = q.toString();
    return this.request<SavedPage>(`/me/saved${qs ? `?${qs}` : ""}`);
  }

  // ── C9: bots + /remind slash ────────────────────────────────────────────

  /** C9: slash commands run in a channel (the composer routes '/' lines
   * here). 400 carries the usage/unknown-command text in `error`. */
  async runCommand(channelId: string, command: string): Promise<CommandResult> {
    return this.request<CommandResult>(`/channels/${channelId}/commands`, {
      method: "POST",
      json: { command },
    });
  }

  // ── C6: admin console (admin-role-gated server-side) ───────────────────

  async adminUsers(q?: string): Promise<AdminUser[]> {
    const params = new URLSearchParams();
    if (q) params.set("q", q);
    const qs = params.toString();
    const v = await this.request<{ users: AdminUser[] }>(`/admin/users${qs ? `?${qs}` : ""}`);
    return v.users;
  }

  /** C6: invite — the temp password is shown to the admin ONCE. */
  async inviteUser(body: {
    email: string;
    display_name: string;
    role?: "member" | "admin";
  }): Promise<{ user: User; temp_password: string }> {
    return this.request<{ user: User; temp_password: string }>("/admin/users", {
      method: "POST",
      json: body,
    });
  }

  async deactivateUser(userId: string): Promise<void> {
    await this.requestVoid(`/admin/users/${userId}/deactivate`, { method: "POST" });
  }

  async enableUser(userId: string): Promise<void> {
    await this.requestVoid(`/admin/users/${userId}/enable`, { method: "POST" });
  }

  async setUserRole(userId: string, role: "member" | "admin"): Promise<void> {
    await this.request<Record<string, never>>(`/admin/users/${userId}/role`, {
      method: "POST",
      json: { role },
    });
  }

  async adminTeams(): Promise<AdminTeam[]> {
    const v = await this.request<{ teams: AdminTeam[] }>("/admin/teams");
    return v.teams;
  }

  async createTeam(body: {
    name: string;
    member_ids: string[];
    admin_ids: string[];
  }): Promise<AdminTeam> {
    const v = await this.request<{ team: AdminTeam }>("/admin/teams", {
      method: "POST",
      json: body,
    });
    return v.team;
  }

  /** C9: list bots + token state (admin). NO token material in the body. */
  async listBots(): Promise<BotRow[]> {
    const v = await this.request<BotList>("/admin/bots");
    return v.bots;
  }

  /** C9: create a bot (admin). The plaintext token comes back ONCE. */
  async createBot(name: string): Promise<BotCreated> {
    return this.request<BotCreated>("/admin/bots", { method: "POST", json: { name } });
  }

  /** C9: revoke a bot token (admin). Idempotent — re-revoking is a no-op. */
  async revokeBot(botId: string): Promise<{ ok: true; revoked: boolean }> {
    return this.request<{ ok: true; revoked: boolean }>(`/admin/bots/${botId}/revoke`, {
      method: "POST",
    });
  }

  async getCompanySettings(): Promise<CompanySettings> {
    return this.request<CompanySettings>("/admin/settings");
  }

  async updateCompanySettings(patch: Partial<CompanySettings>): Promise<CompanySettings> {
    return this.request<CompanySettings>("/admin/settings", { method: "PUT", json: patch });
  }

  // ── C7b: audit log ─────────────────────────────────────────────────────

  /**
   * C7b: paged audit log (newest first). `limit` is clamped to 1..=200
   * server-side (default 50); pass `before_id` from a previous page's
   * `next_before_id` to load older rows.
   */
  async auditLog(opts: {
    action?: string;
    actor_id?: string;
    limit?: number;
    before_id?: number;
  } = {}): Promise<AuditPage> {
    const params = new URLSearchParams();
    if (opts.action) params.set("action", opts.action);
    if (opts.actor_id) params.set("actor_id", opts.actor_id);
    if (opts.limit !== undefined) params.set("limit", String(opts.limit));
    if (opts.before_id !== undefined) params.set("before_id", String(opts.before_id));
    return this.request<AuditPage>(`/admin/audit?${params.toString()}`);
  }

  /**
   * C7b: the audit log as CSV (text/csv, up to 50 000 rows). Returns the
   * blob; the caller drops it into a download link. Same 401-rotation
   * contract as the JSON path.
   */
  async auditCsv(opts: { action?: string; actor_id?: string } = {}): Promise<Blob> {
    const params = new URLSearchParams();
    if (opts.action) params.set("action", opts.action);
    if (opts.actor_id) params.set("actor_id", opts.actor_id);
    const res = await this.raw(`/admin/audit/export?${params.toString()}`);
    return res.blob();
  }

  // ── C12b: analytics (admin, read-only) ─────────────────────────────────

  /** C12b: admin analytics overview — headline counts + top 10 channels
   * (30d). Read-only: the server logs no audit events for it. */
  async analyticsOverview(): Promise<AnalyticsOverview> {
    return this.request<AnalyticsOverview>("/admin/analytics/overview");
  }

  /** C12b: daily activity over a 14/30/90-day UTC window (ascending,
   * zero-filled). Any other value is a 400 from the server. */
  async analyticsActivity(days: number): Promise<AnalyticsActivity> {
    return this.request<AnalyticsActivity>(`/admin/analytics/activity?days=${days}`);
  }

  /** Login (no bearer needed; no 401 retry). */
  async login(email: string, password: string): Promise<TokenPair> {
    return this.request<TokenPair>("/auth/login", { method: "POST", json: { email, password } }, true);
  }

  /**
   * C7a: LDAP/AD login — same session contract as password login (the
   * server resolves the user from the directory by email and returns the
   * same token-pair shape).
   */
  async ldapLogin(user: string, password: string): Promise<TokenPair> {
    return this.request<TokenPair>(
      "/auth/ldap/login",
      { method: "POST", json: { user, password } },
      true,
    );
  }

  /** C7a: which login methods the server has enabled (drives the page UI). */
  async ssoMethods(): Promise<SsoMethods> {
    return this.request<SsoMethods>("/auth/sso/methods");
  }

  /** Bootstrap registration (open in C2; gated in C6). */
  async register(email: string, password: string, displayName: string): Promise<TokenPair> {
    return this.request<TokenPair>(
      "/auth/register",
      { method: "POST", json: { email, password, display_name: displayName } },
      true,
    );
  }

  /** Logout: best effort — the local session ends either way. */
  async logout(): Promise<void> {
    const access = this.hooks.accessToken();
    const refresh = loadRefreshToken();
    try {
      await fetch("/auth/logout", {
        method: "POST",
        body: JSON.stringify({ access_token: access, refresh_token: refresh }),
      });
    } catch {
      // offline or server gone — local logout still proceeds
    }
  }
}
