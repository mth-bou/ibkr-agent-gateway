CREATE TABLE IF NOT EXISTS live_execution_reservations (
    account_id_hash TEXT PRIMARY KEY,
    idempotency_key TEXT NOT NULL UNIQUE
);
