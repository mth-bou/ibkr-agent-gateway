# Implementation Plan: Broker and Paper Qualification

Use the existing single Rust package and CPAPI read/write boundaries. Correct
paper receipt validation first. Store complete submitted tickets in the existing
SQLite workflow database; use atomic state transitions to prevent simultaneous
or uncertain modifications from reusing a stale ticket. Send a flat full-ticket
modification request and parse broker acknowledgements without treating an
unconfirmed warning as success. Reuse HTTP clients and avoid lock guards across
network awaits.

Add process-level paper lifecycle/restart contracts against a local HTTP fixture,
then update operator instructions and measured validation results. Actual IBKR
qualification remains a separate acceptance gate.
