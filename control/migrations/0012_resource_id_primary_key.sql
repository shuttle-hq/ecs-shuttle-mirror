BEGIN;

ALTER TABLE resources DROP CONSTRAINT resources_pkey;

ALTER TABLE resources ADD PRIMARY KEY (id);

ALTER TABLE resources ADD CONSTRAINT unique_type_project_id UNIQUE (type, project_id);

COMMIT;
