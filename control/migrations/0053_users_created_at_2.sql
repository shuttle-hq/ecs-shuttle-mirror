-- all created_at for non-deleted users have been backfilled, can now use the default as other tables
-- set created_at to now for deleted users (it shouldn't matter)
UPDATE users SET created_at = CURRENT_TIMESTAMP WHERE created_at IS NULL;
ALTER TABLE users ALTER COLUMN created_at SET NOT NULL;
ALTER TABLE users ALTER COLUMN created_at SET DEFAULT CURRENT_TIMESTAMP;
