ALTER TABLE projects ADD COLUMN compute_tier TEXT NOT NULL DEFAULT 'xs';

CREATE OR REPLACE VIEW active_projects AS (
  SELECT
    id,
    user_id,
    name,
    secret,
    nonce,
    created_at,
    updated_at,
    deleted_at,
    repo_uri,
    cluster_arn,
    cloudmap_service_id,
    cloudmap_namespace_id,
    cloudmap_namespace_name,
    compute_tier
  FROM projects
  WHERE deleted_at IS NULL
);
