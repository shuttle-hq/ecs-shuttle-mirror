CREATE TABLE IF NOT EXISTS team_memberships (
    -- in this phase, the team owner is seen as the actual team
    team_user_id TEXT NOT NULL REFERENCES users(user_id),
    user_id TEXT NOT NULL REFERENCES users(user_id),
    PRIMARY KEY (team_user_id, user_id),
    CHECK (team_user_id != user_id)
);
