CREATE TABLE IF NOT EXISTS team_invites (
    id TEXT NOT NULL PRIMARY KEY,
    team_id TEXT NOT NULL REFERENCES users(user_id),
    email_anon TEXT NOT NULL,
    email_hash BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_team_invites_team_id ON team_invites (team_id);
-- allow just one active invite per email per team
CREATE UNIQUE INDEX idx_team_invites_unique_team_id_email_hash ON team_invites (team_id, email_hash);
