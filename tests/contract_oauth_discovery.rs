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

use ibkr_agent_gateway::testing::mcp::{
    http_auth::{RemoteMcpAuthVerifier, authorize_remote_request_with_verifier},
    http_server::{
        HttpMcpRequest, HttpMcpRuntime, handle_http_mcp_request,
        handle_http_mcp_request_with_runtime,
    },
};
use std::collections::BTreeMap;

fn expected_challenge() -> &'static str {
    "Bearer resource_metadata=\"https://gateway.example.com/.well-known/oauth-protected-resource/mcp\""
}

#[test]
fn missing_and_malformed_credentials_advertise_absolute_resource_metadata_without_trusting_headers()
-> TestResult {
    let config = remote_oauth::remote_config()?;
    let jwks = remote_oauth::jwks();
    let verifier = RemoteMcpAuthVerifier::new(&config, &jwks)?;
    let runtime = HttpMcpRuntime::new(&config, &jwks)?;
    for authorization in [None, Some("Bearer malformed"), Some("Bearer a..b")] {
        let mut headers = BTreeMap::from([
            ("host".into(), "attacker.example".into()),
            ("x-forwarded-host".into(), "attacker.example".into()),
            ("x-forwarded-proto".into(), "http".into()),
        ]);
        if let Some(value) = authorization {
            headers.insert("authorization".into(), value.into());
        }
        let denied = authorize_remote_request_with_verifier(
            &config,
            &verifier,
            &headers,
            "ibkr:accounts:read",
        )
        .err()
        .ok_or("unauthorized call accepted")?;
        assert_eq!(denied.status, 401);
        assert_eq!(
            denied.headers.get("www-authenticate").map(String::as_str),
            Some(expected_challenge())
        );
        let request = HttpMcpRequest {
            path: "/mcp".into(),
            headers,
            tool_name: Some("ibkr_accounts_list".into()),
            body: json!({}),
        };
        let denied = handle_http_mcp_request_with_runtime(&config, &runtime, &request);
        assert_eq!(denied.status, 401);
        assert_eq!(
            denied.headers.get("www-authenticate").map(String::as_str),
            Some(expected_challenge())
        );
    }
    Ok(())
}

#[test]
fn metadata_is_discoverable_at_the_resource_path_and_the_root_alias_without_credentials()
-> TestResult {
    let mut config = remote_oauth::remote_config()?;
    let jwks = remote_oauth::jwks();
    for resource in [
        "https://gateway.example.com/mcp",
        "https://gateway.example.com/public/mcp",
        "https://gateway.example.com/public/mcp/",
    ] {
        config.resource = Some(Url::parse(resource)?);
        let runtime = HttpMcpRuntime::new(&config, &jwks)?;
        let resource_path = config.resource.as_ref().ok_or("resource")?.path();
        for path in [
            "/.well-known/oauth-protected-resource".to_string(),
            format!("/.well-known/oauth-protected-resource{resource_path}"),
        ] {
            let request = HttpMcpRequest {
                path,
                headers: BTreeMap::new(),
                tool_name: None,
                body: json!({}),
            };
            let direct = handle_http_mcp_request(&config, None, &request);
            let prepared = handle_http_mcp_request_with_runtime(&config, &runtime, &request);
            assert_eq!(direct.status, 200);
            assert_eq!(prepared.status, 200);
            assert_eq!(direct.body["resource"], resource);
            assert_eq!(
                direct.body["authorization_servers"],
                json!([remote_oauth::ISSUER])
            );
        }
    }
    Ok(())
}

#[test]
fn invalid_resource_configuration_does_not_fall_back_to_a_relative_or_untrusted_challenge()
-> TestResult {
    let jwks = remote_oauth::jwks();
    for resource in [
        None,
        Some("http://gateway.example/mcp"),
        Some("https://user:pass@gateway.example/mcp"),
        Some("https://gateway.example/mcp?redirect=evil"),
        Some("https://gateway.example/mcp#fragment"),
        Some("mailto:gateway@example.com"),
    ] {
        let mut config = remote_oauth::remote_config()?;
        config.resource = resource.map(Url::parse).transpose()?;
        let verifier = RemoteMcpAuthVerifier::new(&config, &jwks)?;
        let denied = authorize_remote_request_with_verifier(
            &config,
            &verifier,
            &BTreeMap::new(),
            "ibkr:accounts:read",
        )
        .err()
        .ok_or("unauthorized call accepted")?;
        assert_eq!(denied.status, 500, "invalid resource {resource:?}");
        assert!(!denied.headers.contains_key("www-authenticate"));
    }
    Ok(())
}

#[test]
fn metadata_url_preserves_the_configured_origin_port_and_encoded_resource_path() -> TestResult {
    use ibkr_agent_gateway::testing::mcp::oauth_metadata::{
        is_protected_resource_metadata_path, protected_resource_metadata_url,
    };
    let mut config = remote_oauth::remote_config()?;
    for (resource, metadata) in [
        (
            "https://gateway.example/",
            "https://gateway.example/.well-known/oauth-protected-resource",
        ),
        (
            "https://gateway.example:8443/team%2Fone/mcp",
            "https://gateway.example:8443/.well-known/oauth-protected-resource/team%2Fone/mcp",
        ),
    ] {
        config.resource = Some(Url::parse(resource)?);
        assert_eq!(protected_resource_metadata_url(&config)?.as_str(), metadata);
        assert!(is_protected_resource_metadata_path(
            &config,
            Url::parse(metadata)?.path()
        ));
        assert!(!is_protected_resource_metadata_path(
            &config,
            "/.well-known/oauth-protected-resource/other"
        ));
    }
    Ok(())
}

#[test]
fn bearer_preflight_reports_discovery_without_claiming_to_authenticate_a_structural_token()
-> TestResult {
    use ibkr_agent_gateway::testing::mcp::http_auth::require_bearer_token;
    let config = remote_oauth::remote_config()?;
    for value in ["Basic example", "Bearer ", "Bearer a..c", "Bearer a.b.c.d"] {
        let headers = BTreeMap::from([("Authorization".into(), value.into())]);
        let response = require_bearer_token(&config, &headers)
            .err()
            .ok_or("invalid Bearer accepted")?;
        assert_eq!(response.status, 401);
        assert_eq!(
            response.headers.get("www-authenticate").map(String::as_str),
            Some(expected_challenge())
        );
    }
    let headers = BTreeMap::from([("Authorization".into(), "bearer a.b.c".into())]);
    assert_eq!(
        require_bearer_token(&config, &headers).map_err(|_| "structural token refused")?,
        "a.b.c"
    );
    let verifier = RemoteMcpAuthVerifier::new(&config, &remote_oauth::jwks())?;
    assert!(
        authorize_remote_request_with_verifier(&config, &verifier, &headers, "ibkr:accounts:read")
            .is_err()
    );
    Ok(())
}

#[test]
fn unauthorized_facade_responses_include_discovery_when_keys_are_unavailable() -> TestResult {
    let config = remote_oauth::remote_config()?;
    let request = HttpMcpRequest {
        path: "/mcp".into(),
        headers: BTreeMap::new(),
        tool_name: Some("ibkr_accounts_list".into()),
        body: json!({}),
    };
    for jwks in [
        None,
        Some(ibkr_agent_gateway::testing::oauth::Jwks { keys: vec![] }),
    ] {
        let response = handle_http_mcp_request(&config, jwks.as_ref(), &request);
        assert_eq!(response.status, 401);
        assert_eq!(
            response.headers.get("www-authenticate").map(String::as_str),
            Some(expected_challenge())
        );
    }
    Ok(())
}
