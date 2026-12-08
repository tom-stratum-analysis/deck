-- 0008_notifications_admin.sql — C6: notifications + admin console.
--
-- Adds per-user notification settings (DND override + daily window, email
-- digest), per-channel notification levels, the notification inbox,
-- company-wide settings, and the user-management columns on users
-- (role / disabled / must_change_password / last login).

ALTER TABLE users
    ADD COLUMN role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('member', 'admin')),
    ADD COLUMN disabled_at TIMESTAMPTZ,
    ADD COLUMN must_change_password BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN last_login_at TIMESTAMPTZ;

-- Per-user notification settings. One row per user, created on first save;
-- reads tolerate the missing row (defaults: no DND, digest on).
CREATE TABLE user_settings (
    user_id            UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    dnd_override_until TIMESTAMPTZ, -- manual DND; active while > now()
    dnd_daily_start    TEXT CHECK (dnd_daily_start ~ '^([01][0-9]|2[0-3]):[0-5][0-9]$'),
    dnd_daily_end      TEXT CHECK (dnd_daily_end ~ '^([01][0-9]|2[0-3]):[0-5][0-9]$'),
    email_digest       BOOLEAN NOT NULL DEFAULT true,
    -- Cursor for the hourly bundled email digest (C6): only notifications
    -- created after this moment are included in the next digest.
    last_digest_sent_at TIMESTAMPTZ,
    updated_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Per-(user, channel) notification level. Missing row = 'always'.
CREATE TABLE channel_prefs (
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    channel_id UUID NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    level      TEXT NOT NULL DEFAULT 'always' CHECK (level IN ('always', 'mentions', 'never')),
    PRIMARY KEY (user_id, channel_id)
);

-- Notification inbox: one row per targeted user per triggering message.
CREATE TABLE notifications (
    id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    channel_id UUID NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL CHECK (kind IN ('mention', 'here', 'all')),
    read_at    TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Unread list is the hot path: partial index over the unread rows only.
CREATE INDEX notifications_unread_idx ON notifications(user_id, read_at) WHERE read_at IS NULL;
CREATE INDEX notifications_created_idx ON notifications(user_id, created_at DESC);

-- Company-wide settings, single row (id = 1), seeded below.
CREATE TABLE company_settings (
    id                SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    company_name      TEXT NOT NULL DEFAULT 'Company',
    registration_open BOOLEAN NOT NULL DEFAULT true,
    max_upload_mb     INT NOT NULL DEFAULT 50,
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO company_settings (id) VALUES (1);
