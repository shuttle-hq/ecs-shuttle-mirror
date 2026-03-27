-- Associate a project_id to a build for analytical purposes
ALTER TABLE builds
    ADD COLUMN project_id TEXT
;
