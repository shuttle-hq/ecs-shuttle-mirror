ALTER TABLE resources DROP CONSTRAINT unique_type_project_id;

CREATE UNIQUE INDEX unique_type_project_id_non_deleted_resources
ON resources (type, project_id)
WHERE (deleted_at IS NULL);
