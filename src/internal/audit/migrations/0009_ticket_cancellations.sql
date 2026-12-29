-- An independent marker must survive a late submit/modify response.
-- Each attempt can only release its own marker on a proven pre-send failure.
CREATE TABLE IF NOT EXISTS broker_ticket_cancellations (
    account_hash TEXT NOT NULL,
    broker_order_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    PRIMARY KEY (account_hash, broker_order_id, attempt_id)
);
