-- 0010: audit log + retention policy (C7b)
--
-- audit_events is append-only: nothing in the codebase updates or deletes
-- its rows. The retention sweep purges messages, never audit history —
-- the retention.purged row IS the audit trail of the purge.

CREATE TABLE audit_events (
  id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  actor_id UUID REFERENCES users(id) ON DELETE SET NULL,
  actor_source TEXT NOT NULL DEFAULT 'user'
    CHECK (actor_source IN ('user','system','scim','sso')),
  -- Denormalized so rows stay useful when actor_id is NULL (unknown
  -- actor, e.g. failed logins) or the account is deleted later (SET NULL).
  actor_email TEXT,
  action TEXT NOT NULL,
  target_type TEXT,
  target_id TEXT,
  meta JSONB NOT NULL DEFAULT '{}'::jsonb,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX audit_events_created_idx ON audit_events (created_at DESC);
CREATE INDEX audit_events_actor_idx ON audit_events (actor_id, created_at);
CREATE INDEX audit_events_action_idx ON audit_events (action);

-- Retention policy: NULL (the default) = keep messages forever.
-- When set to N, the daily sweep deletes messages older than N days.
ALTER TABLE company_settings
  ADD COLUMN retention_days INT
  CHECK (retention_days IS NULL OR retention_days >= 1);
