-- 0001_core.sql — users and the immutable core-team membership.
--
-- Core-team rule: every user automatically and permanently belongs to the one
-- company-wide team. The invariant is enforced structurally, not procedurally:
-- a core_membership row is created in the SAME transaction as the user (see
-- db::create_user_with_core_membership) and a trigger below makes the row
-- immutable — no UPDATE or DELETE can ever succeed on it.
--
-- Note: a dedicated INSERT-only database role for the app is deferred to the
-- RLS/roles chunk; the trigger is the current enforcement.

CREATE TABLE users (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    email         TEXT NOT NULL,
    display_name  TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    totp_secret   TEXT,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Case-insensitive unique email (citetext equivalent without the extension).
CREATE UNIQUE INDEX users_email_lower_key ON users (lower(email));

CREATE TABLE core_membership (
    user_id   UUID PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    joined_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE OR REPLACE FUNCTION core_membership_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'core membership is immutable';
END;
$$;

CREATE TRIGGER core_membership_immutable
    BEFORE UPDATE OR DELETE ON core_membership
    FOR EACH ROW
    EXECUTE FUNCTION core_membership_immutable();
