-- Records of the resources we provision for users.
CREATE TABLE IF NOT EXISTS resources (
    id TEXT,                                                   -- A ULID prefixed with res_ to uniquely identify a resource.
    project_id TEXT REFERENCES projects (id),         -- Identifier of the project this resource belongs to.
    type TEXT,                                        -- Type of resource this is.
    data BYTEA,                                                -- Data about this resource.
    config BYTEA,                                              -- The config to create the object for this resource.
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP, -- Time this resource was created.
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP, -- Time this resource was last updated.              
    PRIMARY KEY (project_id, type)
);

CREATE INDEX IF NOT EXISTS id_idx ON resources(id);

CREATE TRIGGER resources_update_trigger BEFORE UPDATE ON resources
   FOR EACH ROW EXECUTE PROCEDURE sync_updated_at();
