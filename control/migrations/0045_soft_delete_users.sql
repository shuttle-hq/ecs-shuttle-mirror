ALTER TABLE users DROP COLUMN has_access_to_beta;

ALTER TABLE users ADD COLUMN deleted_at TIMESTAMPTZ;

CREATE VIEW active_users AS (
    SELECT * FROM users WHERE deleted_at IS NULL
);
