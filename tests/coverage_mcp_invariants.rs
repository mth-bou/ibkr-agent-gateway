#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/remote_oauth.rs"]
mod remote_oauth;

use ibkr_agent_gateway::testing::{
    auth::{MARKETDATA_READ, ORDERS_PREVIEW, PORTFOLIO_READ},
    mcp::http_server::{
        HttpMcpRequest, HttpMcpRuntime, handle_http_mcp_request,
        handle_http_mcp_request_with_runtime,
    },
};
use serde_json::json;
use std::collections::BTreeMap;
use time::{Duration, OffsetDateTime};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn http_facades_require_market_access_for_impact_and_benchmark_only() -> TestResult {
    let mut config = remote_oauth::remote_config()?;
    config.allowed_scopes = vec![
        ORDERS_PREVIEW.into(),
        PORTFOLIO_READ.into(),
        MARKETDATA_READ.into(),
    ];
    let keys = remote_oauth::jwks();
    let runtime = HttpMcpRuntime::new(&config, &keys)?;
    let benchmark = json!({"account_id":"A","benchmark_contract_id":"12"});
    for market_access in [false, true] {
        let grants = if market_access {
            &config.allowed_scopes[..]
        } else {
            &config.allowed_scopes[..2]
        };
        let token = remote_oauth::token(
            remote_oauth::ISSUER,
            remote_oauth::AUDIENCE,
            &grants.join(" "),
            OffsetDateTime::now_utc() + Duration::minutes(5),
        )?;
        let expected = if market_access { 200 } else { 403 };
        for (name, body, status) in [
            ("ibkr_portfolio_performance", json!({"account_id":"A"}), 200),
            ("ibkr_portfolio_performance", benchmark.clone(), expected),
            (
                "ibkr_portfolio_performance",
                json!({"arguments": benchmark}),
                expected,
            ),
            (
                "ibkr_portfolio_performance",
                json!({"params":{"name":"ibkr_portfolio_performance","arguments":benchmark}}),
                expected,
            ),
            (
                "ibkr_order_impact",
                json!({"account_id":"A","preview_id":"test"}),
                expected,
            ),
        ] {
            let request = HttpMcpRequest {
                path: "/mcp".into(),
                headers: BTreeMap::from([("authorization".into(), format!("Bearer {token}"))]),
                tool_name: Some(name.into()),
                body,
            };
            let response = handle_http_mcp_request(&config, Some(&keys), &request);
            assert_eq!(response.status, status, "{name}");
            assert_eq!(
                response,
                handle_http_mcp_request_with_runtime(&config, &runtime, &request)
            );
        }
    }
    Ok(())
}

#[test]
fn remote_identity_requires_both_issuer_and_subject() -> TestResult {
    use ibkr_agent_gateway::testing::{
        auth::{OAuthContextInput, remote_auth_context_from_input},
        domain::{ErrorCode, RequestId, SessionId},
    };
    for (issuer, subject) in [(" ", "user"), (remote_oauth::ISSUER, "\t")] {
        let input = OAuthContextInput {
            issuer: issuer.into(),
            subject: subject.into(),
            audience: remote_oauth::AUDIENCE.into(),
            scopes: [PORTFOLIO_READ.into()].into(),
            expires_at: OffsetDateTime::now_utc() + Duration::minutes(1),
            request_id: RequestId::new(),
            session_id: SessionId::new(),
            token_id_hash: None,
        };
        let error = remote_auth_context_from_input(input)
            .err()
            .ok_or("incomplete OAuth identity accepted")?;
        assert_eq!(error.code, ErrorCode::AuthTokenInvalid);
    }
    Ok(())
}
