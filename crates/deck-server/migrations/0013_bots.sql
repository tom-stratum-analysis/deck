-- C9: bot API — bot identity flag, webhook tokens, /remind reminders.

-- A bot is an ordinary users row with a flag (see bots.rs): it appears in
-- the directory (the web renders a BOT badge), can be @mentioned, and its
-- messages are ordinary messages. It never logs in — its password is an
-- unguessable random hash, same posture as SSO auto-provision — and acts
-- only through a webhook token.
ALTER TABLE users ADD COLUMN is_bot BOOLEAN NOT NULL DEFAULT false;

-- One (or more) webhook tokens per bot. Only the SHA-256 hex of the token
-- is stored: the plaintext deckbot_<64hex> is returned exactly once at
-- creation and is never recoverable (lose it -> revoke + create). The
-- UNIQUE(token_hash) index is the auth-time point lookup.
CREATE TABLE bot_tokens (
    id          TEXT PRIMARY KEY,  -- ULID, app-generated
    bot_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    token_hash  TEXT NOT NULL,
    created_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at  TIMESTAMPTZ,
    UNIQUE (token_hash)
);

-- /remind: one-shot reminders. The sweep (bots.rs) posts `text` into the
-- channel AS THE USER at `due_at`; the FKs drop a reminder when its user,
-- channel, or posted message disappears. posted_message_id is the CAS
-- stamp that keeps two concurrent sweeps from posting the same reminder
-- twice.
CREATE TABLE reminders (
    id                  TEXT PRIMARY KEY,  -- ULID, app-generated
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    channel_id          UUID NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    text                TEXT NOT NULL CHECK (char_length(text) BETWEEN 1 AND 2000),
    due_at              TIMESTAMPTZ NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    posted_message_id   TEXT REFERENCES messages(id) ON DELETE SET NULL
);

-- The sweep only ever selects pending (unposted) reminders, due first —
-- a partial index keeps that scan off already-posted rows.
CREATE INDEX reminders_due_idx ON reminders (due_at) WHERE posted_message_id IS NULL;
