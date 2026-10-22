//! OAuth discovery contracts from RFC 9728 and MCP 2025-11-25.
#![cfg(feature = "unstable-internal-test-support")]
#[path = "common/remote_oauth.rs"]
mod remote_oauth;

use ibkr_agent_gateway::testing::mcp::oauth_metadata::protected_resource_metadata;
use serde_json::json;
use url::Url;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn protected_resource_advertises_issuer_instead_of_its_discovery_document() -> TestResult {
    let mut config = remote_oauth::remote_config()?;
    config.issuer = Some(Url::parse("https://issuer.example/tenant")?);
    config.metadata_url = Some(Url::parse(
        "https://issuer.example/tenant/.well-known/openid-configuration",
    )?);
    let metadata = protected_resource_metadata(&config);
    assert_eq!(
        metadata["authorization_servers"],
        json!(["https://issuer.example/tenant"])
    );
    assert_eq!(metadata["resource"], remote_oauth::AUDIENCE);
    assert_eq!(metadata["scopes_supported"], json!(config.allowed_scopes));
    Ok(())
}

#[test]
fn issuer_discovery_does_not_depend_on_optional_metadata_url() -> TestResult {
    let mut config = remote_oauth::remote_config()?;
    config.metadata_url = None;
    assert_eq!(
        protected_resource_metadata(&config)["authorization_servers"],
        json!([remote_oauth::ISSUER])
    );
    Ok(())
}

#[test]
fn issuer_verification_keys_are_not_advertised_as_resource_signing_keys() -> TestResult {
    let config = remote_oauth::remote_config()?;
    assert!(
        protected_resource_metadata(&config)
            .get("jwks_uri")
            .is_none(),
        "RFC 9728 jwks_uri belongs to resource signing keys; the gateway only has issuer verification keys"
    );
    Ok(())
}
