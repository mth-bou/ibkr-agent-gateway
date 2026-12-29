use super::super::super::{RequestId, ScopeSet, SessionId, serve, tests::single_preview_args};
use super::*;
use crate::internal::{
    audit::AuditTailRequest,
    auth::{ACCOUNTS_READ, HEALTH_READ, LOCAL_SCOPES},
};
use time::OffsetDateTime;

mod sdk_http_interop;
mod transport;

#[tokio::test]
async fn remote_audit_correlates_callers_and_records_auth_and_scope_denials()
-> Result<(), Box<dyn std::error::Error>> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use hmac::{Hmac, Mac};
    let writer = test_writer().await?;
    let backend = fake_backend();
    let live_writer = LocalCandidateLiveWriter;
    let live_config = LiveTradingConfig::default();
    let config = RemoteMcpConfig {
        enabled: true,
        resource: Some(url::Url::parse("https://gateway.example/mcp")?),
        issuer: Some(url::Url::parse("https://issuer.example/")?),
        jwks_url: Some(url::Url::parse("https://issuer.example/jwks")?),
        audiences: vec!["https://gateway.example/mcp".to_string()],
        allowed_scopes: vec![
            HEALTH_READ.to_string(),
            ACCOUNTS_READ.to_string(),
            crate::internal::auth::PORTFOLIO_READ.to_string(),
        ],
        token_id_hmac_secret: Some("synthetic-token-fingerprint-secret".to_string()),
        ..RemoteMcpConfig::default()
    };
    let jwks_url = config.jwks_url.clone().ok_or("jwks")?;
    let jwks = crate::internal::oauth::Jwks {
        keys: vec![crate::internal::oauth::Jwk {
            kid: Some("synthetic-test-key".to_string()),
            kty: "oct".to_string(),
            alg: Some("HS256".to_string()),
            k: Some(URL_SAFE_NO_PAD.encode(b"synthetic-jwt-signing-key")),
            n: None,
            e: None,
        }],
    };
    let mut cache = crate::internal::oauth::JwksCache::default();
    cache.insert(&jwks_url, jwks, OffsetDateTime::now_utc());
    let cache = tokio::sync::Mutex::new(cache);
    let runtime = HttpServeRuntime {
        backend: &backend,
        audit_writer: &writer,
        live_config: &live_config,
        live_writer: &live_writer,
        live_limit_policy: None,
        paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
        paper_trading_config: &crate::internal::config::PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![crate::internal::domain::AccountId::from_static("DU1234567")],
        },
        simulate_paper_groups: true,
        config: &config,
        jwks_url,
        jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
        rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(&config),
    };
    let mut bearer_tokens = Vec::new();
    for (subject, scope, tool, expected_status) in [
        (
            "alice",
            crate::internal::auth::PORTFOLIO_READ,
            "ibkr_account_summary",
            200,
        ),
        (
            "bob",
            crate::internal::auth::PORTFOLIO_READ,
            "ibkr_account_summary",
            200,
        ),
        ("scope-denied", HEALTH_READ, "ibkr_accounts_list", 403),
        ("unknown-tool", HEALTH_READ, "synthetic_unknown_tool", 200),
    ] {
        let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
            &json!({"alg":"HS256", "kid":"synthetic-test-key"}),
        )?);
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"sub":subject, "iss":"https://issuer.example/",
            "aud":"https://gateway.example/mcp", "exp":(OffsetDateTime::now_utc()+time::Duration::minutes(5)).unix_timestamp(), "scope":scope}))?);
        let signing_input = format!("{header}.{claims}");
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"synthetic-jwt-signing-key")?;
        mac.update(signing_input.as_bytes());
        let token = format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        );
        bearer_tokens.push(token.clone());
        let request_id = RequestId::new();
        let session_id = SessionId::new();
        let headers = BTreeMap::from([
            ("authorization".to_string(), format!("Bearer {token}")),
            ("x-request-id".to_string(), request_id.as_uuid().to_string()),
            (
                "mcp-session-id".to_string(),
                session_id.as_uuid().to_string(),
            ),
        ]);
        let response = handle_http_request(&runtime, &cache, ParsedHttpRequest {method:"POST".to_string(),path:"/mcp".to_string(), headers,
            body:serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":tool, "arguments":{"account_id":"DU1234567"}}}))?}).await;
        assert_eq!(
            response.status,
            expected_status,
            "{subject}: {}",
            String::from_utf8_lossy(&response.body)
        );
        let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
        let events = tail
            .events
            .iter()
            .filter(|record| record.event.request_id == request_id)
            .collect::<Vec<_>>();
        assert_eq!(events.len(), 3, "{subject}");
        for record in &events {
            assert_eq!(
                record.event.user_id.as_str(),
                format!("https://issuer.example/:{subject}")
            );
            assert_eq!(record.event.session_id, session_id);
            assert!(record.event.input_hash.is_some());
        }
        assert_eq!(
            events[2].event.event_type,
            crate::internal::audit::AuditEventType::RemoteAuthSucceeded
        );
        assert_eq!(
            events[1].event.event_type,
            crate::internal::audit::AuditEventType::ToolCalled
        );
        if subject == "scope-denied" {
            assert_eq!(
                events[0].event.result_status,
                AuditResultStatus::DeniedScope
            );
        }
    }
    let response = handle_http_request(
        &runtime,
        &cache,
        ParsedHttpRequest {
            method: "POST".to_string(),
            path: "/mcp".to_string(),
            headers: BTreeMap::from([(
                "authorization".to_string(),
                "Bearer synthetic-invalid-bearer".to_string(),
            )]),
            body: serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}))?,
        },
    )
    .await;
    assert_eq!(response.status, 401);
    let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
    assert_eq!(
        tail.events[0].event.event_type,
        crate::internal::audit::AuditEventType::RemoteAuthDenied
    );
    let rendered = serde_json::to_string(&tail)?;
    assert!(!rendered.contains("synthetic-invalid-bearer"));
    for token in bearer_tokens {
        assert!(!rendered.contains(&token));
    }
    Ok(())
}

fn signed_headers(
    overrides: Value,
) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use hmac::{Hmac, Mac};
    let mut claims = json!({"iss":"https://issuer.example/","aud":"https://gateway.example/mcp","sub":"regression-caller",
        "exp":(OffsetDateTime::now_utc()+time::Duration::minutes(10)).unix_timestamp(),
        "scope":LOCAL_SCOPES.join(" ")});
    claims
        .as_object_mut()
        .ok_or("claims")?
        .extend(overrides.as_object().ok_or("overrides")?.clone());
    let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
        &json!({"alg":"HS256","kid":"regression-key"}),
    )?);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
    let input = format!("{header}.{payload}");
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"synthetic-regression-signature-key")?;
    mac.update(input.as_bytes());
    Ok(BTreeMap::from([(
        "authorization".to_string(),
        format!(
            "Bearer {input}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        ),
    )]))
}

fn cached_keys(
    harness: &Harness,
) -> Result<tokio::sync::Mutex<crate::internal::oauth::JwksCache>, Box<dyn std::error::Error>> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut cache = crate::internal::oauth::JwksCache::default();
    cache.insert(
        harness.remote.jwks_url.as_ref().ok_or("JWKS URL")?,
        crate::internal::oauth::Jwks {
            keys: vec![crate::internal::oauth::Jwk {
                kid: Some("regression-key".to_string()),
                kty: "oct".to_string(),
                alg: Some("HS256".to_string()),
                k: Some(URL_SAFE_NO_PAD.encode(b"synthetic-regression-signature-key")),
                n: None,
                e: None,
            }],
        },
        OffsetDateTime::now_utc(),
    );
    Ok(tokio::sync::Mutex::new(cache))
}

fn http_request(
    path: &str,
    headers: BTreeMap<String, String>,
    body: Value,
) -> Result<ParsedHttpRequest, serde_json::Error> {
    Ok(ParsedHttpRequest {
        method: "POST".to_string(),
        path: path.to_string(),
        headers,
        body: serde_json::to_vec(&body)?,
    })
}

fn response_body(response: &HttpResponse) -> Result<Value, serde_json::Error> {
    serde_json::from_slice(&response.body)
}

#[tokio::test]
async fn authenticated_quota_follows_the_user_across_distinct_peers()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = Harness::new().await?;
    harness.remote.rate_limit_max_requests = 1;
    let runtime = harness.http()?;
    let cache = cached_keys(&harness)?;
    for (peer, subject, expected) in [(1, "alice", 200), (2, "alice", 429), (3, "bob", 200)] {
        let response = handle_peer_request(
            &runtime,
            &cache,
            http_request(
                "/mcp",
                signed_headers(json!({"sub":subject}))?,
                json!({"jsonrpc":"2.0","id":peer,"method":"tools/list"}),
            )?,
            Some(std::net::Ipv4Addr::new(192, 0, 2, peer).into()),
        )
        .await;
        assert_eq!(response.status, expected);
        if expected == 429 {
            assert_eq!(response_body(&response)?["error"], "rate_limited");
        }
    }
    Ok(())
}

#[tokio::test]
async fn unrepresentable_expiry_and_blank_subject_fail_before_dispatch()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let runtime = harness.http()?;
    let cache = cached_keys(&harness)?;
    for claims in [json!({"exp":i64::MAX}), json!({"sub":" "})] {
        let response = handle_http_request(
            &runtime,
            &cache,
            http_request(
                "/mcp",
                signed_headers(claims)?,
                json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            )?,
        )
        .await;
        assert_eq!(response.status, 401);
        let body = response_body(&response)?;
        assert_eq!(body["error"], json!(ErrorCode::AuthTokenInvalid));
        assert_eq!(body["message"], "Authentication failed");
    }
    Ok(())
}

#[tokio::test]
async fn http_reports_and_audits_the_missing_market_scope_before_dispatch()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::auth::{MARKETDATA_READ, ORDERS_PREVIEW, PORTFOLIO_READ};
    let harness = Harness::new().await?;
    let runtime = harness.http()?;
    let cache = cached_keys(&harness)?;
    for (name, scope, args) in [
        (
            "ibkr_portfolio_performance",
            PORTFOLIO_READ,
            json!({"account_id":"DU1234567","benchmark_contract_id":"265598"}),
        ),
        (
            "ibkr_order_impact",
            ORDERS_PREVIEW,
            json!({"account_id":"DU1234567","preview_id":uuid::Uuid::new_v4()}),
        ),
    ] {
        let response = handle_http_request(
            &runtime,
            &cache,
            http_request(
                "/mcp",
                signed_headers(json!({"scope":scope}))?,
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":args}}),
            )?,
        )
        .await;
        assert_eq!(response.status, 403, "{name}");
        assert_eq!(
            response_body(&response)?["error"],
            json!(ErrorCode::AuthMissingScope)
        );
        let tail = harness
            .audit
            .tail_verified(AuditTailRequest::new(1))
            .await?;
        let event = &tail.events[0].event;
        assert_eq!(event.result_status, AuditResultStatus::DeniedScope);
        assert_eq!(event.tool_name.as_deref(), Some(name));
        assert_eq!(event.scopes, [MARKETDATA_READ]);
    }
    Ok(())
}

#[tokio::test]
async fn an_unknown_signing_key_requests_one_early_refresh_before_refusing_access()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let mut runtime = harness.http()?;
    let mut cache = cached_keys(&harness)?.into_inner();
    let now = OffsetDateTime::now_utc();
    let mut old_keys = cache
        .get_cached(&runtime.jwks_url, now)
        .ok_or("keys")?
        .clone();
    old_keys.keys[0].kid = Some("old-key".to_owned());
    // HTTPS validation makes the refresh fail locally without contacting an issuer.
    runtime.jwks_url = url::Url::parse("http://issuer.invalid/jwks")?;
    cache.insert(&runtime.jwks_url, old_keys, now - time::Duration::MINUTE);
    let cache = tokio::sync::Mutex::new(cache);
    for expected in [503, 401] {
        let response = handle_http_request(
            &runtime,
            &cache,
            http_request(
                "/mcp",
                signed_headers(json!({}))?,
                json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            )?,
        )
        .await;
        assert_eq!(response.status, expected);
    }
    Ok(())
}

#[tokio::test]
async fn unauthenticated_initialize_challenges_without_contacting_unavailable_jwks()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    // Keep an HTTPS destination open without serving it: fetching JWKS here
    // would time out, and accepting a socket would prove an unwanted fetch.
    let issuer = std::net::TcpListener::bind("127.0.0.1:0")?;
    issuer.set_nonblocking(true)?;
    let mut runtime = harness.http()?;
    runtime.jwks_url = url::Url::parse(&format!("https://{}/jwks", issuer.local_addr()?))?;
    runtime.jwks_client =
        crate::internal::oauth::JwksHttpClient::new(Duration::from_millis(30), 64 * 1024)?;
    let cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
    for (index, authorization) in [
        None,
        Some("Basic synthetic-discovery-secret"),
        Some("Bearer "),
        Some("Bearer synthetic-not-a-jwt"),
        Some("Bearer header..signature"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut headers = BTreeMap::from([(
            "x-request-id".to_string(),
            uuid::Uuid::from_u128(index as u128 + 1).to_string(),
        )]);
        if let Some(value) = authorization {
            headers.insert("authorization".to_string(), value.to_string());
        }
        let response = handle_http_request(
            &runtime,
            &cache,
            http_request(
                "/mcp",
                headers,
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
            )?,
        )
        .await;
        assert_eq!(response.status, 401, "header case {index}");
        assert!(
            response
                .headers
                .get("www-authenticate")
                .is_some_and(|challenge| challenge
                    .contains("https://gateway.example/.well-known/oauth-protected-resource/mcp"))
        );
        let rendered = String::from_utf8_lossy(&response.body);
        assert!(!rendered.contains("synthetic-"));
        assert!(!rendered.contains("header..signature"));
        assert_eq!(
            issuer
                .accept()
                .err()
                .ok_or("JWKS fetch attempted before bearer validation")?
                .kind(),
            std::io::ErrorKind::WouldBlock,
        );
    }
    let tail = harness
        .audit
        .tail_verified(AuditTailRequest::new(10))
        .await?;
    assert_eq!(tail.events.len(), 5, "every denial must be durably audited");
    assert!(
        tail.events
            .iter()
            .all(|row| row.event.result_status == AuditResultStatus::DeniedAuth)
    );
    for index in 1..=5 {
        assert!(
            tail.events
                .iter()
                .any(|row| row.event.request_id.as_uuid() == uuid::Uuid::from_u128(index))
        );
    }
    let rendered = serde_json::to_string(&tail)?;
    assert!(!rendered.contains("synthetic-"));
    assert!(!rendered.contains("header..signature"));
    Ok(())
}

#[tokio::test]
async fn path_aware_discovery_is_public_without_a_working_issuer()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let mut runtime = harness.http()?;
    runtime.jwks_url = url::Url::parse("http://unavailable.example/jwks")?;
    let cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
    ] {
        let response = handle_http_request(
            &runtime,
            &cache,
            ParsedHttpRequest {
                method: "GET".to_string(),
                path: path.to_string(),
                headers: BTreeMap::new(),
                body: Vec::new(),
            },
        )
        .await;
        assert_eq!(response.status, 200, "{path}");
        let metadata = response_body(&response)?;
        assert_eq!(metadata["resource"], "https://gateway.example/mcp");
        assert_eq!(
            metadata["authorization_servers"],
            json!(["https://issuer.example/"])
        );
    }
    assert!(
        harness
            .audit
            .tail_verified(AuditTailRequest::new(10))
            .await?
            .events
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn http_auth_routing_and_discovery_fail_closed_with_safe_responses()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let runtime = harness.http()?;
    let cache = cached_keys(&harness)?;
    let healthy = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_health","arguments":{}}});
    let unknown = handle_http_request(
        &runtime,
        &cache,
        http_request("/not-mcp", BTreeMap::new(), healthy.clone())?,
    )
    .await;
    assert_eq!(unknown.status, 404);
    let invalid_json = handle_http_request(
        &runtime,
        &cache,
        ParsedHttpRequest {
            method: "POST".to_string(),
            path: "/mcp".to_string(),
            headers: BTreeMap::new(),
            body: b"{".to_vec(),
        },
    )
    .await;
    assert_eq!(invalid_json.status, 400);
    assert_eq!(response_body(&invalid_json)?["error"]["code"], -32700);
    let missing = handle_http_request(
        &runtime,
        &cache,
        http_request("/mcp", BTreeMap::new(), healthy.clone())?,
    )
    .await;
    assert_eq!(missing.status, 401);
    assert!(missing.headers.contains_key("www-authenticate"));
    for (claims, code) in [
        (
            json!({"iss":"https://unexpected.example/"}),
            "AUTH_INVALID_ISSUER",
        ),
        (
            json!({"aud":"https://unexpected.example/mcp"}),
            "AUTH_INVALID_AUDIENCE",
        ),
        (json!({"exp":0}), "AUTH_TOKEN_EXPIRED"),
    ] {
        let response = handle_http_request(
            &runtime,
            &cache,
            http_request("/mcp", signed_headers(claims)?, healthy.clone())?,
        )
        .await;
        assert_eq!(response.status, 401);
        assert_eq!(response_body(&response)?["error"], code);
        assert!(!String::from_utf8_lossy(&response.body).contains("Bearer "));
    }
    let accepted = handle_http_request(
        &runtime,
        &cache,
        http_request(
            "/mcp",
            signed_headers(json!({}))?,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )?,
    )
    .await;
    assert_eq!(accepted.status, 202);
    assert!(accepted.body.is_empty());
    let initialized=handle_http_request(&runtime,&cache,http_request("/mcp",signed_headers(json!({}))?,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}))?).await;
    assert_eq!(initialized.status, 200);
    assert_eq!(
        response_body(&initialized)?["result"]["protocolVersion"],
        "2025-11-25"
    );
    let tail = harness
        .audit
        .tail_verified(AuditTailRequest::new(30))
        .await?;
    assert!(
        tail.events
            .iter()
            .any(|row| row.event.result_status == AuditResultStatus::DeniedAuth)
    );
    assert!(
        tail.events
            .iter()
            .any(|row| row.event.result_status == AuditResultStatus::Authenticated)
    );
    assert!(!serde_json::to_string(&tail)?.contains("Bearer "));
    // A bad discovery document and an unavailable discovery endpoint have distinct safe 503s.
    let mut invalid = crate::internal::oauth::JwksCache::default();
    invalid.insert(
        &runtime.jwks_url,
        crate::internal::oauth::Jwks { keys: vec![] },
        OffsetDateTime::now_utc(),
    );
    let response = handle_http_request(
        &runtime,
        &tokio::sync::Mutex::new(invalid),
        http_request("/mcp", signed_headers(json!({}))?, healthy.clone())?,
    )
    .await;
    assert_eq!(response.status, 503);
    assert_eq!(
        response_body(&response)?["message"],
        "Remote MCP cannot prepare token validation"
    );
    let mut unavailable = harness.http()?;
    unavailable.jwks_url = url::Url::parse("http://issuer.example/jwks")?;
    let response = handle_http_request(
        &unavailable,
        &tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default()),
        http_request("/mcp", signed_headers(json!({}))?, healthy)?,
    )
    .await;
    assert_eq!(response.status, 503);
    assert_eq!(
        response_body(&response)?["message"],
        "Remote MCP cannot fetch JWKS"
    );
    Ok(())
}

#[tokio::test]
async fn both_transports_list_paper_bracket_submission_only_for_local_candidates()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::auth::ORDERS_PAPER_SUBMIT;
    use crate::internal::mcp::server::{http_summary, stdio_summary};
    let mut harness = Harness::new().await?;
    harness.scopes = ScopeSet::local_with_paper([ORDERS_PAPER_SUBMIT])?;
    harness.remote.allowed_scopes = vec![ORDERS_PAPER_SUBMIT.to_string()];
    let cache = cached_keys(&harness)?;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    for simulate_groups in [false, true] {
        let mut stdio = harness.tools();
        stdio.simulate_paper_groups = simulate_groups;
        let mut http = harness.http()?;
        http.simulate_paper_groups = simulate_groups;
        let response = handle_http_request(
            &http,
            &cache,
            http_request("/mcp", signed_headers(json!({}))?, request.clone())?,
        )
        .await;
        assert_eq!(response.status, 200);
        let mut expected = vec!["ibkr_paper_order_submit"];
        if simulate_groups {
            expected.push("ibkr_paper_bracket_order_submit");
        }
        assert_eq!(
            stdio_summary(&harness.scopes, stdio.capabilities()).tools,
            expected
        );
        assert_eq!(
            http_summary(&harness.remote, stdio.capabilities())?.tools,
            expected
        );
        for listing in [
            handle_stdio_request(&stdio, &request)
                .await
                .ok_or("stdio listing")?,
            response_body(&response)?,
        ] {
            let listed = listing["result"]["tools"]
                .as_array()
                .ok_or("tools")?
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect::<Vec<_>>();
            assert_eq!(listed, expected);
        }
    }
    Ok(())
}

#[tokio::test]
async fn http_requests_are_refused_when_their_auth_audit_precondition_fails()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let pool = harness.audit.test_pool();
    sqlx_core::query::query("DROP TABLE audit_events")
        .execute(pool)
        .await?;
    let response=handle_http_request(&harness.http()?,&cached_keys(&harness)?,http_request("/mcp",signed_headers(json!({}))?,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_order_preview","arguments":single_preview_args("DU1234567")}}))?).await;
    assert_eq!(response.status, 503);
    assert_eq!(response_body(&response)?["error"], "AUDIT_WRITE_FAILED");
    let mut runtime = harness.http()?;
    runtime.jwks_url = url::Url::parse("http://unavailable.example/jwks")?;
    let unauthenticated = handle_http_request(
        &runtime,
        &tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default()),
        http_request(
            "/mcp",
            BTreeMap::new(),
            json!({"jsonrpc":"2.0","id":2,"method":"initialize"}),
        )?,
    )
    .await;
    assert_eq!(unauthenticated.status, 503);
    assert_eq!(
        response_body(&unauthenticated)?["error"],
        "AUDIT_WRITE_FAILED"
    );
    let (count,): (i64,) =
        sqlx_core::query_as::query_as("SELECT COUNT(*) FROM order_preview_records")
            .fetch_one(pool)
            .await?;
    assert_eq!(count, 0, "preview executed before auth audit was durable");
    Ok(())
}
