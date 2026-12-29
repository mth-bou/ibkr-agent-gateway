#[path = "common/remote_oauth.rs"]
mod remote_oauth;

use ibkr_agent_gateway::testing::auth::{
    ACCOUNTS_READ, HEALTH_READ, ORDERS_LIVE_MODIFY, ORDERS_LIVE_SUBMIT,
};
use ibkr_agent_gateway::testing::config::validate_remote_mcp_config;
use ibkr_agent_gateway::testing::domain::ErrorCode;
use ibkr_agent_gateway::testing::mcp::http_auth::{
    RemoteMcpAuthVerifier, authorize_remote_request_with_verifier,
};
use ibkr_agent_gateway::testing::mcp::http_server::{
    HttpMcpRequest, HttpMcpRuntime, handle_http_mcp_request, handle_http_mcp_request_with_runtime,
};
use std::collections::BTreeMap;
use time::{Duration, OffsetDateTime};

#[test]
fn http_facades_resolve_routing_errors_before_authentication()
-> Result<(), Box<dyn std::error::Error>> {
    let mut config = remote_oauth::remote_config()?;
    let runtime = HttpMcpRuntime::new(&config, &remote_oauth::jwks())?;
    for (enabled, tool, status, code) in [
        (false, None, 404, "remote_mcp_disabled"),
        (true, None, 400, "missing_tool"),
        (true, Some("unknown"), 404, "unknown_tool"),
    ] {
        config.enabled = enabled;
        let request = HttpMcpRequest {
            path: "/mcp".into(),
            headers: BTreeMap::new(),
            tool_name: tool.map(str::to_owned),
            body: serde_json::json!({}),
        };
        let response = handle_http_mcp_request(&config, None, &request);
        assert_eq!(response.status, status);
        assert_eq!(response.body["error"], code);
        assert_eq!(
            response,
            handle_http_mcp_request_with_runtime(&config, &runtime, &request)
        );
    }
    Ok(())
}

#[test]
fn remote_mcp_missing_token_returns_401() -> Result<(), Box<dyn std::error::Error>> {
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers: BTreeMap::new(),
        tool_name: Some("ibkr_accounts_list".to_string()),
        body: serde_json::json!({}),
    };
    let response = handle_http_mcp_request(
        &remote_oauth::remote_config()?,
        Some(&remote_oauth::jwks()),
        &request,
    );

    assert_eq!(response.status, 401);
    assert!(response.headers.contains_key("www-authenticate"));
    assert_eq!(
        response.body["oauth_protected_resource"]["resource"],
        remote_oauth::AUDIENCE
    );
    Ok(())
}

#[test]
fn remote_mcp_requires_token_hash_secret_when_enabled() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = remote_oauth::remote_config()?;
    let secret = config.token_id_hmac_secret.as_deref().ok_or("secret")?;
    assert!(!format!("{config:?}").contains(secret));
    assert!(
        !format!("{:?}", remote_oauth::oauth_config())
            .contains(&format!("{:?}", secret.as_bytes()))
    );
    assert!(
        !serde_json::to_string(&remote_oauth::oauth_config())?.contains("token_id_hmac_secret")
    );
    config.token_id_hmac_secret = Some("x".repeat(31));
    assert!(validate_remote_mcp_config(&config, true).is_err());
    config.token_id_hmac_secret = None;

    let error = validate_remote_mcp_config(&config, true);
    let Err(error) = error else {
        return Err("remote MCP config without token hash secret should be rejected".into());
    };
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert!(error.message.contains("remote_mcp.token_id_hmac_secret"));
    Ok(())
}

#[test]
fn remote_mcp_valid_token_with_missing_scope_returns_403() -> Result<(), Box<dyn std::error::Error>>
{
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        HEALTH_READ,
        OffsetDateTime::now_utc() + Duration::minutes(5),
    )?;
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers,
        tool_name: Some("ibkr_accounts_list".to_string()),
        body: serde_json::json!({}),
    };

    let response = handle_http_mcp_request(
        &remote_oauth::remote_config()?,
        Some(&remote_oauth::jwks()),
        &request,
    );

    assert_eq!(response.status, 403);
    assert_eq!(response.body["error"], "AUTH_MISSING_SCOPE");
    Ok(())
}

#[test]
fn remote_mcp_valid_token_with_scope_is_authorized() -> Result<(), Box<dyn std::error::Error>> {
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        ACCOUNTS_READ,
        OffsetDateTime::now_utc() + Duration::minutes(5),
    )?;
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers,
        tool_name: Some("ibkr_accounts_list".to_string()),
        body: serde_json::json!({}),
    };

    let response = handle_http_mcp_request(
        &remote_oauth::remote_config()?,
        Some(&remote_oauth::jwks()),
        &request,
    );

    assert_eq!(response.status, 200);
    assert_eq!(response.body["status"], "authorized");
    assert_eq!(response.body["scope"], ACCOUNTS_READ);
    Ok(())
}

#[test]
fn remote_mcp_can_authorize_live_tool_when_live_scope_is_allowed()
-> Result<(), Box<dyn std::error::Error>> {
    let mut config = remote_oauth::remote_config()?;
    config.allowed_scopes.push(ORDERS_LIVE_SUBMIT.to_string());
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        ORDERS_LIVE_SUBMIT,
        OffsetDateTime::now_utc() + Duration::minutes(5),
    )?;
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers,
        tool_name: Some("ibkr_live_order_submit".to_string()),
        body: serde_json::json!({}),
    };

    let response = handle_http_mcp_request(&config, Some(&remote_oauth::jwks()), &request);

    assert_eq!(response.status, 200);
    assert_eq!(response.body["status"], "authorized");
    assert_eq!(response.body["scope"], ORDERS_LIVE_SUBMIT);
    Ok(())
}

#[test]
fn remote_mcp_can_authorize_live_modify_when_only_modify_scope_is_allowed()
-> Result<(), Box<dyn std::error::Error>> {
    let mut config = remote_oauth::remote_config()?;
    config.allowed_scopes.push(ORDERS_LIVE_MODIFY.to_string());
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        ORDERS_LIVE_MODIFY,
        OffsetDateTime::now_utc() + Duration::minutes(5),
    )?;
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers,
        tool_name: Some("ibkr_live_order_modify".to_string()),
        body: serde_json::json!({}),
    };

    let response = handle_http_mcp_request(&config, Some(&remote_oauth::jwks()), &request);

    assert_eq!(response.status, 200);
    assert_eq!(response.body["status"], "authorized");
    assert_eq!(response.body["scope"], ORDERS_LIVE_MODIFY);
    Ok(())
}

#[test]
fn remote_mcp_rejects_malformed_bearer_before_crypto() -> Result<(), Box<dyn std::error::Error>> {
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_string(), "Bearer not-a-jwt".to_string());
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers,
        tool_name: Some("ibkr_accounts_list".to_string()),
        body: serde_json::json!({}),
    };

    let response = handle_http_mcp_request(
        &remote_oauth::remote_config()?,
        Some(&remote_oauth::jwks()),
        &request,
    );

    assert_eq!(response.status, 401);
    assert_eq!(response.body["message"], "Authentication failed");
    Ok(())
}

#[test]
fn remote_mcp_authorization_header_is_case_insensitive() -> Result<(), Box<dyn std::error::Error>> {
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        ACCOUNTS_READ,
        OffsetDateTime::now_utc() + Duration::minutes(5),
    )?;
    let mut headers = BTreeMap::new();
    headers.insert("AUTHORIZATION".to_string(), format!("Bearer {token}"));
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers,
        tool_name: Some("ibkr_accounts_list".to_string()),
        body: serde_json::json!({}),
    };

    let response = handle_http_mcp_request(
        &remote_oauth::remote_config()?,
        Some(&remote_oauth::jwks()),
        &request,
    );

    assert_eq!(response.status, 200);
    assert_eq!(response.body["status"], "authorized");
    Ok(())
}

#[test]
fn remote_mcp_auth_preserves_valid_request_and_session_headers()
-> Result<(), Box<dyn std::error::Error>> {
    let config = remote_oauth::remote_config()?;
    let jwks = remote_oauth::jwks();
    let verifier = RemoteMcpAuthVerifier::new(&config, &jwks)?;
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        ACCOUNTS_READ,
        OffsetDateTime::now_utc() + Duration::minutes(5),
    )?;
    let request_id = uuid::Uuid::parse_str("018f6f68-0a5f-7777-9000-000000000001")?;
    let session_id = uuid::Uuid::parse_str("018f6f68-0a5f-7777-9000-000000000002")?;
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    headers.insert("x-request-id".to_string(), request_id.to_string());
    headers.insert("mcp-session-id".to_string(), session_id.to_string());

    let context =
        authorize_remote_request_with_verifier(&config, &verifier, &headers, ACCOUNTS_READ)
            .map_err(|response| format!("auth failed: {:?}", response.body))?;

    assert_eq!(context.request_id.as_uuid(), request_id);
    assert_eq!(context.session_id.as_uuid(), session_id);
    Ok(())
}

#[test]
fn malformed_bearer_attempts_share_the_runtime_quota() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = remote_oauth::remote_config()?;
    config.rate_limit_max_requests = 1;
    let runtime = HttpMcpRuntime::new(&config, &remote_oauth::jwks())?;
    let request = HttpMcpRequest {
        path: "/mcp".into(),
        headers: BTreeMap::from([("authorization".into(), "Bearer malformed".into())]),
        tool_name: Some("ibkr_accounts_list".into()),
        body: serde_json::json!({}),
    };
    let denied = handle_http_mcp_request_with_runtime(&config, &runtime, &request);
    assert_eq!(denied.status, 401);
    assert_eq!(denied.body["error"], "AUTH_TOKEN_INVALID");
    assert!(denied.headers.contains_key("www-authenticate"));
    let limited = handle_http_mcp_request_with_runtime(&config, &runtime, &request);
    assert_eq!(limited.status, 429);
    Ok(())
}

#[test]
fn remote_mcp_runtime_rate_limits_repeated_authorization_attempts()
-> Result<(), Box<dyn std::error::Error>> {
    let config = remote_oauth::remote_config()?;
    let jwks = remote_oauth::jwks();
    let runtime = HttpMcpRuntime::new(&config, &jwks)?;
    let token = remote_oauth::token(
        remote_oauth::ISSUER,
        remote_oauth::AUDIENCE,
        ACCOUNTS_READ,
        OffsetDateTime::now_utc() + Duration::minutes(5),
    )?;
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    headers.insert("x-forwarded-for".to_string(), "203.0.113.10".to_string());
    let request = HttpMcpRequest {
        path: "/mcp".to_string(),
        headers,
        tool_name: Some("ibkr_accounts_list".to_string()),
        body: serde_json::json!({}),
    };

    for _ in 0..120 {
        let response = handle_http_mcp_request_with_runtime(&config, &runtime, &request);
        assert_eq!(response.status, 200);
    }

    let response = handle_http_mcp_request_with_runtime(&config, &runtime, &request);
    assert_eq!(response.status, 429);
    assert_eq!(response.body["error"], "rate_limited");
    Ok(())
}
