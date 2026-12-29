#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::{
    config::{RemoteMcpConfig, remote_mcp::*, validate_remote_mcp_config},
    domain::ErrorCode,
};
use serde_json::json;

#[test]
fn legacy_remote_settings_apply_bounded_defaults_and_reject_out_of_range_overrides()
-> Result<(), Box<dyn std::error::Error>> {
    let source = json!({
        "enabled": true, "bind_address": "127.0.0.1:8080",
        "resource": "https://gateway.invalid/mcp", "issuer": "https://identity.invalid",
        "jwks_url":"https://identity.invalid/jwks",
        "audiences": ["gateway"], "allowed_scopes": ["ibkr:health:read"],
        "clock_skew_seconds": 0, "token_id_hmac_secret":"private-fixture-key-never-serialized"
    });
    let config: RemoteMcpConfig = serde_json::from_value(source.clone())?;
    validate_remote_mcp_config(&config, true)?;
    assert_eq!(config.max_connections, DEFAULT_MAX_CONNECTIONS);
    assert_eq!(
        config.rate_limit_window_seconds,
        DEFAULT_RATE_LIMIT_WINDOW_SECONDS
    );
    assert_eq!(
        config.rate_limit_max_requests,
        DEFAULT_RATE_LIMIT_MAX_REQUESTS
    );
    assert!(!serde_json::to_string(&config)?.contains("private-fixture"));
    for (field, maximum) in [
        ("clock_skew_seconds", MAX_CLOCK_SKEW_SECONDS),
        ("max_connections", MAX_MAX_CONNECTIONS as u64),
        (
            "rate_limit_max_requests",
            u64::from(MAX_RATE_LIMIT_MAX_REQUESTS),
        ),
        ("rate_limit_window_seconds", MAX_RATE_LIMIT_WINDOW_SECONDS),
    ] {
        let mut updated = source.clone();
        updated[field] = json!(maximum);
        validate_remote_mcp_config(&serde_json::from_value(updated.clone())?, true)?;
        updated[field] = json!(maximum + 1);
        let invalid = validate_remote_mcp_config(&serde_json::from_value(updated)?, true);
        assert!(
            matches!(invalid,Err(e) if e.code==ErrorCode::ConfigInvalid && e.message.contains(field))
        );
    }
    Ok(())
}
