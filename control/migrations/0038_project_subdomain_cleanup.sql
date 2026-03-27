-- remove the project_subdomain column
DROP MATERIALIZED VIEW IF EXISTS domain_routes;
CREATE MATERIALIZED VIEW IF NOT EXISTS domain_routes AS
  SELECT
    D.fqdn AS fqdn,
    P.id as project_id,
    P.cloudmap_namespace_name AS cloudmap_namespace_name
  FROM
    domains AS D
    JOIN active_projects AS P
      ON D.project_id = P.id
;
-- materialized view with fast fqdn lookups is what proxy needs
CREATE UNIQUE INDEX domain_route_fqdn ON domain_routes(fqdn);
