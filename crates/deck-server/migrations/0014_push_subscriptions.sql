-- C10a: Web Push subscriptions — the out-of-band notification channel.
--
-- One row per (user, browser push endpoint). `endpoint` is the push
-- SERVICE url the browser's pushManager returns (always https); making
-- (user_id, endpoint) the primary key turns re-PUTs into an idempotent
-- upsert, which is the recovery path for browsers that rotate
-- subscriptions silently (storage changes, app updates, SW rebuilds).
CREATE TABLE push_subscriptions (
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    endpoint   TEXT NOT NULL,
    p256dh     TEXT NOT NULL,
    auth       TEXT NOT NULL,
    user_agent TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, endpoint)
);
