ALTER TABLE deployments
    ADD desired_state TEXT DEFAULT 'running'::TEXT;

ALTER TABLE deployments
    ADD task_id TEXT DEFAULT NULL;

ALTER TABLE deployments
    ADD task_def_version INTEGER DEFAULT 0 NOT NULL;
