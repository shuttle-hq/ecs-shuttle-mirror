DROP TABLE IF EXISTS locks;

ALTER TABLE subscriptions ALTER COLUMN created_at SET NOT NULL;
ALTER TABLE subscriptions ALTER COLUMN updated_at SET NOT NULL;

DROP TRIGGER sync_users_updated_at ON subscriptions;
CREATE TRIGGER subscriptions_update_trigger
BEFORE UPDATE
ON subscriptions
FOR EACH ROW
EXECUTE PROCEDURE sync_updated_at();

ALTER TABLE deployments ALTER COLUMN project_id SET NOT NULL;

ALTER TABLE custom_certificates ALTER COLUMN subject SET NOT NULL;

ALTER TABLE builds ADD CONSTRAINT builds_project_id_fkey
FOREIGN KEY (project_id) REFERENCES projects(id);
