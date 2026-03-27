CREATE TABLE IF NOT EXISTS events (
	id TEXT PRIMARY KEY,
	raw_event JSONB NOT NULL,
	inserted_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX idx_event_type ON events ((raw_event->>'detail-type'));
