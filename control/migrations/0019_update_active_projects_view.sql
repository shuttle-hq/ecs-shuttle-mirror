-- Add cluster arn to active projects view.
CREATE OR REPLACE VIEW active_projects AS (
  SELECT id, user_id, name, secret, nonce, created_at, updated_at, deleted_at, repo_uri, cluster_arn
  FROM projects
  WHERE deleted_at IS NULL
);
