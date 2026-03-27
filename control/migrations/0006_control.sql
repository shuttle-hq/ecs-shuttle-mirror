CREATE TABLE IF NOT EXISTS projects (
  id TEXT NOT NULL PRIMARY KEY,
  user_id TEXT NOT NULL REFERENCES users (user_id),
  project_name TEXT NOT NULL,
  project_secret TEXT NOT NULL,
  nonce TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE (user_id, project_name)
);

CREATE TABLE IF NOT EXISTS custom_domains (
  fqdn TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES projects (id),
  user_id TEXT NOT NULL REFERENCES users (user_id),
  certificate TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  private_key TEXT NOT NULL
);

CREATE TRIGGER projects_update_trigger BEFORE UPDATE ON projects
   FOR EACH ROW EXECUTE PROCEDURE sync_updated_at();

CREATE TRIGGER custom_domains_update_trigger BEFORE UPDATE ON custom_domains
   FOR EACH ROW EXECUTE PROCEDURE sync_updated_at();