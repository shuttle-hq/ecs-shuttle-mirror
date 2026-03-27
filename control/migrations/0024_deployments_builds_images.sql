-- Deployments are no longer required to come from a build.
ALTER TABLE deployments ALTER COLUMN build_id DROP NOT NULL;
-- The image that gets deployed
ALTER TABLE deployments ADD COLUMN image_tag TEXT;

-- Move build metadata to builds table
ALTER TABLE deployments
    DROP COLUMN git_commit_id,
    DROP COLUMN git_commit_msg,
    DROP COLUMN git_branch_name,
    DROP COLUMN git_dirty
;
ALTER TABLE builds
    ADD COLUMN git_commit_id TEXT,
    ADD COLUMN git_commit_msg TEXT,
    ADD COLUMN git_branch_name TEXT,
    ADD COLUMN git_dirty BOOLEAN
;
