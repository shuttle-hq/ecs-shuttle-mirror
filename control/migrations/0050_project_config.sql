--- A Project Config contains a project's runtime configuration
CREATE TABLE IF NOT EXISTS project_config (
  project_id TEXT PRIMARY KEY,
  raw_json JSONB NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
);

DROP TRIGGER IF EXISTS project_config_update_trigger ON project_config CASCADE;
CREATE TRIGGER project_config_update_trigger BEFORE UPDATE ON project_config
   FOR EACH ROW EXECUTE PROCEDURE sync_updated_at();

-- Assume all projects at this point are Pingora projects
INSERT INTO project_config (project_id, raw_json)
SELECT id, json_build_object(
    'cluster_arn', cluster_arn,
    'cloudmap_namespace_id', cloudmap_namespace_id,
    'cloudmap_namespace_name', cloudmap_namespace_name,
    'compute_tier', compute_tier,
    'type', 'Pingora'
) FROM projects
ON CONFLICT DO NOTHING;

DROP INDEX IF EXISTS idx_project_config_cloudmap_namespace_id_partial CASCADE;
CREATE INDEX idx_project_config_cloudmap_namespace_id_partial ON project_config USING BTREE ((project_config.raw_json->'cloudmap_namespace_id'))
WHERE project_config.raw_json->'cloudmap_namespace_id' IS NOT NULL;
