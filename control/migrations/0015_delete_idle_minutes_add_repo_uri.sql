-- Required because we can't replace a view that drop a column.
DROP VIEW active_projects;
-- We need to remove the `idle_minutes` column from the view.
CREATE VIEW active_projects AS (
  SELECT id, user_id, name, secret, nonce, created_at, updated_at, deleted_at
  FROM projects
  WHERE deleted_at IS NULL
);

ALTER TABLE projects DROP COLUMN idle_minutes;
ALTER TABLE projects ADD COLUMN repo_uri TEXT;
