ALTER TABLE resources
ADD COLUMN state TEXT NOT NULL;

CREATE OR REPLACE VIEW active_resources AS (
  SELECT id, project_id, type, data, config, created_at, updated_at, deleted_at, state
  FROM resources
  WHERE deleted_at IS NULL
);
