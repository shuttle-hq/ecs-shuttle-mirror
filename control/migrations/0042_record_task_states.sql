-- Should we have a foreign key to deployments? Then we would have to guarantee that a deployment
-- exists before inserting a task, whereas now we can receive a task event just before a deployment
-- event, and arrive in the correct state.
CREATE TABLE IF NOT EXISTS tasks (
	id TEXT NOT NULL UNIQUE, 	   	    -- Our internal ID for each task, `task_ulid`
	task_arn TEXT NOT NULL PRIMARY KEY, -- Globally unique ECS task arn
	ecs_deployment_id TEXT NOT NULL,
	state TEXT NOT NULL,                -- ECS task state, e.g. PROVISIONING, RUNNING
	desired_state TEXT NOT NULL,
	event_version INT NOT NULL,         -- the version field of the latest received task event
	started_at TIMESTAMPTZ,             -- when the task was started
 	stopping_at TIMESTAMPTZ,            -- when the task stopping process started
    stopped_at TIMESTAMPTZ,             -- when the task was stopped
 	stopped_reason TEXT,                -- the reason the task was stopped
    stop_code TEXT,
	inserted_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS ecs_depl_id_idx ON tasks(ecs_deployment_id);
