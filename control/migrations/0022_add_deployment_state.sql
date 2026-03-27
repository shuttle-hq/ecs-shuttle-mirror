ALTER TABLE deployments
ADD COLUMN state TEXT DEFAULT 'pending';
