CREATE TABLE IF NOT EXISTS approval_reservations (
    approval_id TEXT PRIMARY KEY,
    idempotency_key TEXT NOT NULL,
    reserved_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS approval_reservation_workflow ON approval_reservations(idempotency_key);
