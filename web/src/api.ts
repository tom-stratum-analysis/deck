import type {
  Channel,
  DirectoryUser,
  FileAttachment,
  Message,
  MessagePage,
  ReactionResult,
  ThreadPage,
  TokenPair,
  User,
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
    const headers = new Headers(init?.headers);
    const token = this.hooks.accessToken();
    if (token) headers.set("Authorization", `Bearer ${token}`);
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
      return this.request<T>(path, init, true);
    }
    if (!res.ok) {
      if (res.status === 401) this.hooks.onSessionLost();
      throw await ApiError.from(res);
    }
    return (await res.json()) as T;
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

  /** Login (no bearer needed; no 401 retry). */
  async login(email: string, password: string): Promise<TokenPair> {
    return this.request<TokenPair>("/auth/login", { method: "POST", json: { email, password } }, true);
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
