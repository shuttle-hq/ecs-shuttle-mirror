ALTER TABLE users ADD COLUMN suspended_at TIMESTAMPTZ;

-- add new col to view
CREATE OR REPLACE VIEW active_users AS (
    SELECT * FROM users WHERE deleted_at IS NULL
);
