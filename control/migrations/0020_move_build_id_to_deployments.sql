-- Non-null before we fill the table.
ALTER TABLE deployments ADD COLUMN build_id TEXT REFERENCES builds (id);

UPDATE deployments 
SET build_id = B.id
FROM deployments D
  INNER JOIN builds B
  ON D.id = B.deployment_id
;

-- There should always be a build existing before creating a deployment,
-- otherwise we can't deploy anything.
ALTER TABLE deployments ALTER COLUMN build_id SET NOT NULL;
ALTER TABLE builds DROP COLUMN deployment_id;
