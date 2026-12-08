-- 0012_pins_saved.sql — channel pins (admin-managed) + per-user bookmarks (C8b).
--
-- message_pins: channel-level pins. One pin per message per channel (the
-- composite PK makes pin/unpin idempotent at the SQL level). created_by is
-- the admin who pinned (NULL if that account is later deleted — the pin
-- survives; the FK is ON DELETE SET NULL).
CREATE TABLE message_pins (
    channel_id  UUID NOT NULL REFERENCES channels ON DELETE CASCADE,
    message_id  TEXT NOT NULL REFERENCES messages ON DELETE CASCADE,
    created_by  UUID REFERENCES users ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (channel_id, message_id)
);

-- bookmarks: personal saved items (Slack-style "Saved"). Strictly per-user:
-- the composite PK includes user_id, and the only query shapes are
-- per-user lists (see pins.rs).
CREATE TABLE bookmarks (
    user_id     UUID NOT NULL REFERENCES users ON DELETE CASCADE,
    channel_id  UUID NOT NULL REFERENCES channels ON DELETE CASCADE,
    message_id  TEXT NOT NULL REFERENCES messages ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, channel_id, message_id)
);

-- /me/saved keyset list: (user_id, created_at DESC, message_id DESC). The
-- message_id tie-break makes the page cursor exact when two bookmarks share
-- a timestamp (e.g. inserts in the same millisecond).
CREATE INDEX bookmarks_user_keyset_idx
    ON bookmarks (user_id, created_at DESC, message_id DESC);
