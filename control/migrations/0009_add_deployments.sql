CREATE TABLE IF NOT EXISTS deployments (
  id TEXT PRIMARY KEY,
  project_id TEXT,
  git_commit_id TEXT,
  git_commit_msg TEXT,
  git_branch_name TEXT,
  git_dirty BOOLEAN,
  created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  ecs_deployment_id TEXT UNIQUE
);

CREATE TRIGGER deployments_update_trigger BEFORE UPDATE ON deployments
   FOR EACH ROW EXECUTE PROCEDURE sync_updated_at();
