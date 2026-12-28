CREATE TABLE IF NOT EXISTS broker_order_tickets (
    account_hash TEXT NOT NULL,
    broker_order_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('ready', 'modifying', 'blocked')),
    PRIMARY KEY(account_hash, broker_order_id)
);
