//! RFC 9110 auth-scheme casing and RFC 6750 SP separation.
#![cfg(feature = "unstable-internal-test-support")]
#[path = "common/remote_oauth.rs"]
mod remote_oauth;

use ibkr_agent_gateway::testing::mcp::{
    http_auth::{RemoteMcpAuthVerifier, authorize_remote_request_with_verifier},
    http_server::{
        HttpMcpRequest, HttpMcpRuntime, handle_http_mcp_request,
        handle_http_mcp_request_with_runtime,
    },
};
use serde_json::json;
use std::collections::BTreeMap;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn valid_rs256_credentials_accept_case_insensitive_scheme_and_one_or_more_spaces() -> TestResult {
    let config = remote_oauth::remote_config()?;
    let jwks = remote_oauth::rsa_jwks();
    let verifier = RemoteMcpAuthVerifier::new(&config, &jwks)?;
    let runtime = HttpMcpRuntime::new(&config, &jwks)?;
    for prefix in [
        "Bearer ",
        "bearer ",
        "BEARER ",
        "bEaReR ",
        "Bearer    ",
        "bEaReR   ",
    ] {
        let headers = BTreeMap::from([(
            "AuThOrIzAtIoN".into(),
            format!("{prefix}{}", remote_oauth::rs256_token()),
        )]);
        assert!(
            authorize_remote_request_with_verifier(
                &config,
                &verifier,
                &headers,
                "ibkr:accounts:read"
            )
            .is_ok(),
            "valid credentials refused for scheme {prefix:?}"
        );
        let request = HttpMcpRequest {
            path: "/mcp".into(),
            headers,
            tool_name: Some("ibkr_accounts_list".into()),
            body: json!({}),
        };
        assert_eq!(
            handle_http_mcp_request(&config, Some(&jwks), &request).status,
            200,
            "one-shot facade: {prefix:?}"
        );
        assert_eq!(
            handle_http_mcp_request_with_runtime(&config, &runtime, &request).status,
            200,
            "prepared facade: {prefix:?}"
        );
    }
    Ok(())
}

#[test]
fn authorization_must_be_unambiguous_across_header_casings() -> TestResult {
    let config = remote_oauth::remote_config()?;
    let jwks = remote_oauth::rsa_jwks();
    let runtime = HttpMcpRuntime::new(&config, &jwks)?;
    let request = HttpMcpRequest {
        path: "/mcp".into(),
        headers: BTreeMap::from([
            (
                "Authorization".into(),
                format!("Bearer {}", remote_oauth::rs256_token()),
            ),
            ("authorization".into(), "Bearer other".into()),
        ]),
        tool_name: Some("ibkr_accounts_list".into()),
        body: json!({}),
    };
    for denied in [
        handle_http_mcp_request(&config, Some(&jwks), &request),
        handle_http_mcp_request_with_runtime(&config, &runtime, &request),
    ] {
        assert_eq!(denied.status, 401);
        assert!(denied.headers.contains_key("www-authenticate"));
    }
    Ok(())
}

#[test]
fn permissive_scheme_casing_does_not_accept_invalid_tokens_or_separators() -> TestResult {
    let config = remote_oauth::remote_config()?;
    let jwks = remote_oauth::rsa_jwks();
    let verifier = RemoteMcpAuthVerifier::new(&config, &jwks)?;
    for value in [
        "Basic header.claims.signature".into(),
        "Bearer".into(),
        "bEaReR   ".into(),
        format!("bEaReR\t{}", remote_oauth::rs256_token()),
        format!("bEaReR {} another-token", remote_oauth::rs256_token()),
        "BEARER header..signature".into(),
        "Bearer one.two.three.four".into(),
        // A structured credential still needs signature verification.
        format!(
            "bEaReR {}.QUJDRA",
            remote_oauth::rs256_token()
                .rsplit_once('.')
                .ok_or("JWT fixture")?
                .0
        ),
    ] {
        let headers = BTreeMap::from([("authorization".into(), value)]);
        let denied = authorize_remote_request_with_verifier(
            &config,
            &verifier,
            &headers,
            "ibkr:accounts:read",
        )
        .err()
        .ok_or("invalid bearer accepted")?;
        assert_eq!(denied.status, 401);
        assert!(denied.headers.contains_key("www-authenticate"));
    }
    Ok(())
}
