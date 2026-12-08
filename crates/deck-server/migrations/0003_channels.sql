-- 0003_channels.sql — channels, membership, and the per-channel sequence.
--
-- channels.team_id NULL = company-wide (core-team) channel.

CREATE TABLE channels (
    id         UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name       TEXT NOT NULL,
    is_private BOOLEAN NOT NULL DEFAULT false,
    topic      TEXT,
    team_id    UUID REFERENCES teams ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- NULLs are distinct in this unique index, so name uniqueness is only
    -- enforced per team; core channels (team_id IS NULL) may share names and
    -- are de-duplicated at the application level.
    UNIQUE (team_id, name)
);

CREATE TABLE channel_members (
    channel_id UUID NOT NULL REFERENCES channels ON DELETE CASCADE,
    user_id    UUID NOT NULL REFERENCES users ON DELETE CASCADE,
    joined_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (channel_id, user_id)
);

-- Per-channel message sequence. next_channel_seq() hands out monotonically
-- increasing BIGINT values; the row-level FOR UPDATE lock serializes all
-- inserts for a channel on this single row, so seqs are unique and gap-free.
CREATE TABLE channels_seq (
    channel_id UUID PRIMARY KEY REFERENCES channels ON DELETE CASCADE,
    next_seq   BIGINT NOT NULL DEFAULT 1
);

CREATE OR REPLACE FUNCTION next_channel_seq(p_channel_id UUID) RETURNS BIGINT
LANGUAGE plpgsql AS $$
DECLARE
    old_seq BIGINT;
BEGIN
    -- Lazily create the sequence row so callers never have to manage it.
    INSERT INTO channels_seq (channel_id)
    VALUES (p_channel_id)
    ON CONFLICT (channel_id) DO NOTHING;

    SELECT next_seq INTO old_seq
    FROM channels_seq
    WHERE channel_id = p_channel_id
    FOR UPDATE;

    UPDATE channels_seq
    SET next_seq = next_seq + 1
    WHERE channel_id = p_channel_id;

    RETURN old_seq;
END;
$$;
