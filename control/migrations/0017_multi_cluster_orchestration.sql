-- This is breaking for existing projects, so they must be deleted
-- before starting the stack.
ALTER TABLE IF EXISTS projects
ADD COLUMN cluster_arn TEXT NOT NULL;

-- This is breaking for existing deployments, so they must be deleted
-- before starting the stack.
ALTER TABLE IF EXISTS deployments
ADD COLUMN cluster_arn TEXT NOT NULL;