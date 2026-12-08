-- 0005_auth_files.sql — rotating refresh tokens and the (schema-only) file
-- registry; file storage itself lands in C5.

CREATE TABLE refresh_tokens (
    id         UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id    UUID NOT NULL REFERENCES users ON DELETE CASCADE,
    token_hash TEXT NOT NULL UNIQUE, -- SHA-256 hex of the token; the token itself is never stored
    family_id  UUID NOT NULL,        -- rotation family; replay detection revokes the whole family
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX refresh_tokens_family_idx ON refresh_tokens (family_id);

CREATE TABLE files (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    sha256       TEXT NOT NULL UNIQUE, -- content-addressed dedup key
    size         BIGINT NOT NULL,
    content_type TEXT NOT NULL,
    uploaded_by  UUID NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
