-- nullable to allow backfilling dates. can be made NOT NULL after that
ALTER TABLE users ADD COLUMN created_at TIMESTAMPTZ;

ALTER TABLE users ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP;

CREATE TRIGGER users_update_trigger BEFORE UPDATE ON users
   FOR EACH ROW EXECUTE PROCEDURE sync_updated_at();

-- add new cols to view
CREATE OR REPLACE VIEW active_users AS (
    SELECT * FROM users WHERE deleted_at IS NULL
);
