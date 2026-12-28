# Synthetic SDK interoperability key

These RSA private/public fixtures exist only to sign deterministic local test
credentials for independent MCP SDK transport tests. They are publicly committed
test data and must never be used for a deployed issuer. Tests sign short-lived
RS256 JWTs using Ring; no issuer or provider network request is needed.
