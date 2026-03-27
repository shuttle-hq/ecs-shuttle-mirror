//! Proxy's SQL queries against the Control Postgres DB are kept here so that
//! Control's DB tests can cover them.

pub const PROXY_GET_DOMAIN_CERT_SQL: &str = "
SELECT
    C.id, C.subject, C.full_chain, C.private_key, C.not_after, C.acm_cert_arn
FROM
    custom_certificates AS C
    JOIN domains AS D
        ON D.custom_certificate_id = C.id
WHERE
    D.fqdn = $1
    AND C.deleted_at IS NULL
    AND C.acm_cert_arn IS NULL
";

/// EXPLAIN:
/// Limit  (cost=0.44..4.49 rows=1 width=128)
pub const PROXY_GET_DOMAIN_ROUTE_SQL: &str = "
SELECT
    D.fqdn AS fqdn,
    P.id AS project_id,
    C.raw_json->>'cloudmap_namespace_name' AS cloudmap_namespace_name
FROM
    domains AS D
    JOIN projects AS P
        ON D.project_id = P.id
    JOIN project_config AS C
        ON P.id = C.project_id
WHERE
    fqdn = $1
LIMIT 1
";
