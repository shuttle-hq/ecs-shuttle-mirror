-- For advisary locks
CREATE TABLE IF NOT EXISTS locks (id INTEGER);
DELETE FROM locks;
-- Add a dummy row that the locks can be held on
INSERT INTO locks VALUES (1);
