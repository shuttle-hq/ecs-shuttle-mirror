CREATE TABLE IF NOT EXISTS feature_flags (
    -- the id of the user/team/project/thing the flag is for
    entity TEXT NOT NULL,
    -- the feature flag, defined in application code
    flag TEXT NOT NULL,
    PRIMARY KEY (entity, flag)
);
CREATE INDEX idx_feature_flags_entity ON feature_flags (entity);
