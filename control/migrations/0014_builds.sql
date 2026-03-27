CREATE TABLE builds (
  id TEXT,
  deployment_id TEXT NOT NULL UNIQUE REFERENCES deployments (id),
  code_build_id TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP, 
  updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP, 
  started_at TIMESTAMPTZ,
  done_at TIMESTAMPTZ,
  failure_reason TEXT,
  PRIMARY KEY (id)
);


CREATE TRIGGER builds_update_trigger BEFORE UPDATE ON builds
   FOR EACH ROW EXECUTE PROCEDURE sync_updated_at();
