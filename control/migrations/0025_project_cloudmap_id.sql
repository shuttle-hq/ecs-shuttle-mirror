ALTER TABLE projects ADD COLUMN cloudmap_service_id TEXT;
CREATE OR REPLACE VIEW active_projects AS (
  SELECT id, user_id, name, secret, nonce, created_at, updated_at, deleted_at, repo_uri, cluster_arn, cloudmap_service_id
  FROM projects
  WHERE deleted_at IS NULL
);
