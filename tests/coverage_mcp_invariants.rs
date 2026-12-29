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

#[test]
fn one_shot_auth_preserves_identity_and_intersects_scopes_without_exposing_config() -> TestResult {
    use ibkr_agent_gateway::testing::{
        auth::{ACCOUNTS_READ, AuthContext, AuthContextSource, LocalUser},
        domain::{ErrorCode, LocalUserId},
        mcp::http_auth::authorize_remote_request,
    };
    let config = remote_oauth::remote_config()?;
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        &format!("{ACCOUNTS_READ} {MARKETDATA_READ}"),
        OffsetDateTime::now_utc() + Duration::minutes(1),
    )?;
    let headers = BTreeMap::from([("authorization".into(), format!("Bearer {token}"))]);
    let keys = remote_oauth::jwks();
    let remote = authorize_remote_request(&config, &keys, &headers, ACCOUNTS_READ)
        .map_err(|_| "valid token denied")?;
    let context = AuthContext::from(remote.clone());
    assert_eq!(context.source, AuthContextSource::RemoteOauth);
    assert_eq!(context.user_id, remote.user_id);
    assert_eq!(context.request_id, remote.request_id);
    assert_eq!(context.session_id, remote.session_id);
    assert!(context.scopes.contains(ACCOUNTS_READ));
    assert!(!context.scopes.contains(MARKETDATA_READ));
    let local = LocalUser {
        user_id: LocalUserId::from_static("local-test"),
        display_name: None,
        allowed_scopes: remote.scopes.clone(),
    };
    let local_context = AuthContext::local(&local, remote.request_id, remote.session_id);
    assert_eq!(local_context.source, AuthContextSource::LocalConfig);
    assert_eq!(local_context.user_id, local.user_id);
    assert_eq!(local_context.request_id, context.request_id);
    assert_eq!(local_context.session_id, context.session_id);
    assert_eq!(local_context.scopes, context.scopes);

    let mut missing_issuer = config.clone();
    missing_issuer.issuer = None;
    let mut missing_jwks = config.clone();
    missing_jwks.jwks_url = None;
    let mut weak_key = config;
    weak_key.token_id_hmac_secret = Some("private-key".into());
    for invalid in [missing_issuer, missing_jwks, weak_key] {
        let response = authorize_remote_request(&invalid, &keys, &headers, ACCOUNTS_READ)
            .err()
            .ok_or("invalid authenticator accepted")?;
        assert_eq!(response.status, 500);
        assert_eq!(response.body["error"], json!(ErrorCode::ConfigInvalid));
        assert!(!response.body.to_string().contains("private-key"));
        assert!(!response.body.to_string().contains(&token));
    }
    Ok(())
}

#[test]
fn incomplete_auth_audit_results_are_never_successful() {
    use ibkr_agent_gateway::testing::{
        audit::{AuditDecision, AuditEventType, AuditResultStatus},
        oauth::audit::build_remote_auth_audit_event,
    };
    let event = build_remote_auth_audit_event(
        "anonymous",
        remote_oauth::ISSUER,
        Vec::new(),
        AuditResultStatus::Failed,
        None,
        None,
    );
    assert_eq!(event.decision, AuditDecision::Refuse);
    assert_eq!(event.event_type, AuditEventType::RemoteAuthDenied);
}

#[test]
fn catalog_counts_and_audit_scopes_match_registered_tools() -> TestResult {
    use ibkr_agent_gateway::testing::mcp::{
        broker_tool_schemas, local_tool_schemas,
        registry::{audit_scope, broker_tool_schema_count},
        serve_http_description, serve_stdio_description,
        tools::audit::{audit_export_schema, audit_tail_schema},
    };
    let config = remote_oauth::remote_config()?;
    assert_eq!(broker_tool_schema_count(), broker_tool_schemas().len());
    assert_eq!(audit_scope(), audit_tail_schema().scope);
    let all = local_tool_schemas();
    for audit in [audit_tail_schema(), audit_export_schema()] {
        assert_eq!(all.iter().find(|t| t.name == audit.name), Some(&audit));
    }
    assert!(serve_stdio_description().contains(&format!(" {} tools ", all.len())));
    let description = serve_http_description(&config)?;
    assert!(description.contains(&config.bind_address));
    let readable = all
        .iter()
        .filter(|t| config.allowed_scopes.contains(&t.scope))
        .count();
    assert!(description.contains(&format!(" {readable} tools ")));
    Ok(())
}

#[test]
fn argument_errors_report_safe_actionable_constraints() -> TestResult {
    use ibkr_agent_gateway::testing::{domain::ErrorCode, mcp::registry::validate_tool_arguments};
    let modify = json!({"account_id":"private-account","broker_order_id":"12","idempotency_key":"private-key"});
    let mut conflicting = modify.clone();
    conflicting["trailing_percent"] = json!("2");
    conflicting["stop_price"] = json!("40");
    for (name, args, fragment) in [
        ("unknown", json!({}), "Unknown MCP tool"),
        ("ibkr_audit_tail", json!({"limit":-1}), "at least 0"),
        (
            "ibkr_audit_export",
            json!({"limit":u64::MAX}),
            "at most 4294967295",
        ),
        (
            "ibkr_paper_order_modify",
            modify,
            "at least one order change",
        ),
        (
            "ibkr_paper_order_modify",
            conflicting,
            "only one of stop_price",
        ),
    ] {
        let error = validate_tool_arguments(name, &args)
            .err()
            .ok_or("bad arguments accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(error.message.contains(fragment), "{}", error.message);
        assert!(!serde_json::to_string(&error)?.contains("private-"));
    }
    Ok(())
}
