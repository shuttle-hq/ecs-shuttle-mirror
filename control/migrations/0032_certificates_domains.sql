-- drop old unused table
DROP TABLE IF EXISTS custom_domains;

CREATE TABLE IF NOT EXISTS acme_challenges (
  well_known_value TEXT PRIMARY KEY,
  key_auth TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS custom_certificates (
  id TEXT PRIMARY KEY,
  subject TEXT,
  full_chain TEXT NOT NULL,
  private_key TEXT NOT NULL, -- blank after delete
  not_after TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
  deleted_at TIMESTAMPTZ
);
CREATE UNIQUE INDEX custom_certificates_unique_subject
  ON custom_certificates(subject)
  WHERE deleted_at IS NULL;
CREATE TRIGGER sync_custom_certificates_updated_at
  BEFORE UPDATE ON custom_certificates
  FOR EACH ROW
    EXECUTE PROCEDURE sync_updated_at();

-- no timestamps since the linked project and/or cert has those fields,
-- this table is just the links between them
CREATE TABLE IF NOT EXISTS domains (
  fqdn TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES projects(id),
  -- null means this domain uses the default wildcard cert
  custom_certificate_id TEXT REFERENCES custom_certificates(id)
);
-- allow quick lookups for all domains on a project
CREATE INDEX domains_project_id ON domains(project_id);

CREATE MATERIALIZED VIEW IF NOT EXISTS domain_routes AS
  SELECT
    D.fqdn AS fqdn,
    P.id as project_id,
    P.cloudmap_namespace_name AS cloudmap_namespace_name,
    CONCAT(P.name, '-', P.nonce) AS project_subdomain
  FROM
    domains AS D
    JOIN projects AS P
      ON D.project_id = P.id
;
-- materialized view with fast fqdn lookups is what proxy needs
CREATE UNIQUE INDEX domain_route_fqdn ON domain_routes(fqdn);

CREATE OR REPLACE FUNCTION refresh_domain_routes()
  RETURNS TRIGGER
  LANGUAGE PLPGSQL
AS $$
BEGIN
  REFRESH MATERIALIZED VIEW CONCURRENTLY domain_routes;
  RETURN NULL;
END
$$;

-- assumes that all project fields used in the materialized view are never updated
-- (an update on projects won't trigger this)
CREATE TRIGGER refresh_domain_routes_trigger
  AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON domains
  FOR EACH STATEMENT
    EXECUTE PROCEDURE refresh_domain_routes();
