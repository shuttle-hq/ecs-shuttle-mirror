ALTER TABLE deployments
ADD CONSTRAINT deployments_project_id_fkey
FOREIGN KEY (project_id) REFERENCES projects(id);
