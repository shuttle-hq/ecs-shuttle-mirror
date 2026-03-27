ALTER TABLE projects DROP CONSTRAINT projects_user_id_project_name_key;
CREATE UNIQUE INDEX projects_unique_non_deleted_project_name_per_user ON projects (user_id, name) WHERE (deleted_at IS NULL);
