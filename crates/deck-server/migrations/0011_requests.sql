-- 0011: C8a — feature/bug request queue.
--
-- `requests` is the visible backlog (board) behind /requests: any member
-- files one, every member can see them, admins triage. The id is a ULID
-- TEXT primary key (same convention as messages) so rows are
-- lexicographically = chronologically ordered, which the keyset list
-- pagination relies on.

CREATE TABLE requests (
  id TEXT PRIMARY KEY,
  requester_id UUID REFERENCES users(id) ON DELETE SET NULL,
  requester_email TEXT,
  title TEXT NOT NULL CHECK (char_length(title) BETWEEN 1 AND 200),
  body TEXT NOT NULL DEFAULT '' CHECK (char_length(body) <= 20000),
  kind TEXT NOT NULL DEFAULT 'feature'
    CHECK (kind IN ('feature', 'bug', 'question')),
  status TEXT NOT NULL DEFAULT 'pending'
    CHECK (status IN ('pending', 'accepted', 'in_progress', 'done', 'declined')),
  assignee_id UUID REFERENCES users(id) ON DELETE SET NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  closed_at TIMESTAMPTZ,
  close_reason TEXT CHECK (close_reason IS NULL OR char_length(close_reason) <= 500)
);

-- The board's primary sort (per-status columns + "load oldest first").
CREATE INDEX requests_status_idx ON requests (status, created_at DESC);
CREATE INDEX requests_requester_idx ON requests (requester_id);

-- C8a DECISION: one upvote per user (toggleable via PATCH /requests/:id/vote),
-- not multi-emoji reactions. PLAN §6's 'reactions-as-voting' simplified to
-- the single vote that matters: did this user want it?
CREATE TABLE request_votes (
  request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (request_id, user_id)
);

-- The visible backlog also lives in a normal channel (#feature-requests),
-- so requests can be discussed in-thread. Core, company-wide (team_id is
-- NULL), following 0006's 'general' seed pattern.
INSERT INTO channels (id, name, is_private, team_id, created_at)
VALUES (
  ('6f000000-0000-7000-8000-000000000002'::uuid),
  'feature-requests',
  false,
  NULL,
  now()
)
ON CONFLICT (id) DO NOTHING;

-- C8a: 'request_update' notification rows point at a REQUEST, not a message,
-- so message_id becomes nullable (the channel_id FK still anchors the row
-- to the #feature-requests channel). The kind CHECK was auto-named in
-- 0008; drop it defensively so a renamed constraint cannot break re-runs.
ALTER TABLE notifications
  ALTER COLUMN message_id DROP NOT NULL;

-- The bell row links to the request card (the web opens the board and
-- scrolls to it): store the request id on the row itself rather than
-- correlating notifications and requests by timestamp.
ALTER TABLE notifications
  ADD COLUMN request_id TEXT REFERENCES requests(id) ON DELETE SET NULL;

DO $$
BEGIN
  ALTER TABLE notifications DROP CONSTRAINT notifications_kind_check;
EXCEPTION WHEN undefined_object THEN
  NULL;
END
$$;

ALTER TABLE notifications
  ADD CONSTRAINT notifications_kind_check
  CHECK (kind IN ('mention', 'here', 'all', 'request_update'));

-- C8a backfill: users who were already members of 'general' get the new
-- channel on migrate (fresh installs get it in the register tx; this
-- catches deployed databases).
INSERT INTO channel_members (channel_id, user_id)
SELECT fr.id, g.user_id
FROM channels fr
CROSS JOIN (
  SELECT cm.user_id
  FROM channel_members cm
  JOIN channels gc ON gc.id = cm.channel_id
  WHERE gc.name = 'general'
) g
WHERE fr.name = 'feature-requests'
  AND fr.team_id IS NULL
  AND NOT EXISTS (
    SELECT 1 FROM channel_members x
    WHERE x.channel_id = fr.id AND x.user_id = g.user_id);
