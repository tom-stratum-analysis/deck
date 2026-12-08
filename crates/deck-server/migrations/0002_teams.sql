-- 0002_teams.sql — optional teams and memberships.
--
-- The core team is NOT a row in `teams`: it is the company-wide scope,
-- addressed by channels.team_id IS NULL plus core_membership.

CREATE TABLE teams (
    id         UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name       TEXT NOT NULL UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE memberships (
    team_id   UUID NOT NULL REFERENCES teams ON DELETE CASCADE,
    user_id   UUID NOT NULL REFERENCES users ON DELETE CASCADE,
    role      TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    joined_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    left_at   TIMESTAMPTZ,
    PRIMARY KEY (team_id, user_id)
);
