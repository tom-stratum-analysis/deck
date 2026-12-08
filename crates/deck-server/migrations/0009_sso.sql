-- 0009_sso.sql — C7a: SSO identity columns (OIDC + LDAP/AD + SCIM).
--
-- sso_provider records HOW an account authenticates:
--   'password' — the historical path (self-registration / admin invite),
--                the default for every pre-existing row;
--   'oidc'     — linked to / provisioned by an OpenID Connect identity;
--   'ldap'     — linked to / provisioned by a directory (AD) username;
--   'scim'     — provisioned by an enterprise IdP via SCIM v2.
-- sso_subject is the provider-side identity (OIDC `sub`, the LDAP username).
-- NULL for password accounts.
--
-- The partial unique index guarantees that one (provider, subject) pair can
-- never be attached to two Deck accounts — the database-level backstop for
-- the no-cross-provider-linking policy implemented in src/sso.rs.

ALTER TABLE users
    ADD COLUMN sso_provider TEXT NOT NULL DEFAULT 'password'
        CHECK (sso_provider IN ('password', 'oidc', 'ldap', 'scim')),
    ADD COLUMN sso_subject TEXT,
    -- Change timestamp for SCIM v2 `meta.lastModified` (C7a).
    ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE UNIQUE INDEX users_sso_unique
    ON users (sso_provider, sso_subject)
    WHERE sso_provider <> 'password' AND sso_subject IS NOT NULL;
