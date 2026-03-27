-- The domain_routes view is no longer used.
DROP INDEX IF EXISTS domain_route_fqdn;
DROP TRIGGER IF EXISTS refresh_domain_routes_trigger ON projects;
DROP TRIGGER IF EXISTS refresh_domain_routes_trigger ON domains;
DROP FUNCTION IF EXISTS refresh_domain_routes;
DROP MATERIALIZED VIEW IF EXISTS domain_routes;

-- We have to drop, not replace, the active projects view to be able to drop columns from it.
DROP VIEW active_projects;

CREATE VIEW active_projects AS (
  SELECT
    id,
    user_id,
    name,
    secret,
    nonce,
    created_at,
    updated_at,
    deleted_at,
    repo_uri
  FROM projects
  WHERE deleted_at IS NULL
);

ALTER TABLE projects
DROP COLUMN compute_tier,
DROP COLUMN cluster_arn,
DROP COLUMN cloudmap_service_id,
DROP COLUMN cloudmap_namespace_id,
DROP COLUMN cloudmap_namespace_name;
