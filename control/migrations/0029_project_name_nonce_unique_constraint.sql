CREATE UNIQUE INDEX unique_name_nonce_active_projects
ON projects (name, nonce)
WHERE (deleted_at IS NULL);
