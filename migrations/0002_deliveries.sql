CREATE TABLE IF NOT EXISTS deliveries(
    delivery_id TEXT PRIMARY KEY,
    received_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_deliveries_received ON deliveries(received_at);
