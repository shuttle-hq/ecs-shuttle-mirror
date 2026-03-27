ALTER TABLE resources
ADD COLUMN deleted_at TIMESTAMPTZ;

CREATE VIEW active_resources AS
SELECT * FROM resources
WHERE deleted_at IS NULL;

ALTER TABLE projects
ADD COLUMN deleted_at TIMESTAMPTZ;

CREATE VIEW active_projects AS
SELECT * FROM projects
WHERE deleted_at IS NULL;

-- This is an index on the resource ID, which is leftover from a previous migration. The resource
-- id is the primary key now so it doesn't need this index.
DROP INDEX id_idx;

CREATE INDEX resources_proj_id_deleted_at_idx ON resources (project_id, deleted_at);

CREATE INDEX projects_deleted_at ON projects (deleted_at);
