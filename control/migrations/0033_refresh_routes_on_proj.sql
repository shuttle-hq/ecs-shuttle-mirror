-- The assumption in 0032 was incorrect, projects.cloudmap_namespace_name is updated after first deployment
CREATE TRIGGER refresh_domain_routes_trigger
  AFTER UPDATE ON projects
  FOR EACH ROW
  WHEN (OLD.cloudmap_namespace_name IS DISTINCT FROM NEW.cloudmap_namespace_name)
    EXECUTE FUNCTION refresh_domain_routes();
