ALTER TABLE builds
    ADD COLUMN IF NOT EXISTS phase TEXT DEFAULT 'submitted'::TEXT;

UPDATE builds
SET status = CASE
                 WHEN status IN ('success', 'succeeded', 'successful') THEN 'succeeded'
                 WHEN status IN ('error', 'failed', 'errored', 'failure') THEN 'failed'
                 ELSE status END;
