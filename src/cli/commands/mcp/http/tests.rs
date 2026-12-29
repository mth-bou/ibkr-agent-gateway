use super::super::tests::{fake_backend, test_writer};
use super::*;
use crate::internal::orders::LocalCandidateLiveWriter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[cfg(feature = "unstable-internal-test-support")]
mod authenticated;
#[cfg(feature = "unstable-internal-test-support")]
use super::super::tests::Harness;
#[cfg(feature = "unstable-internal-test-support")]
use crate::internal::orders::LocalCandidatePaperWriter;

#[cfg(feature = "unstable-internal-test-support")]
impl Harness {
    fn http(&self) -> Result<HttpServeRuntime<'_>, Box<dyn std::error::Error>> {
        Ok(HttpServeRuntime {
            backend: &self.backend,
            audit_writer: &self.audit,
            live_config: &self.live,
            live_writer: &LocalCandidateLiveWriter,
            live_limit_policy: Some(&self.policy),
            paper_writer: &LocalCandidatePaperWriter,
            paper_trading_config: &self.paper,
            simulate_paper_groups: true,
            config: &self.remote,
            jwks_url: self.remote.jwks_url.clone().ok_or("JWKS URL")?,
            jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &self.remote,
            ),
        })
    }
}

async fn parse_wire_request(raw: Vec<u8>) -> Result<ParsedHttpRequest, GatewayError> {
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(io_error)?;
    let address = listener.local_addr().map_err(io_error)?;
    let client = async {
        let mut stream = TcpStream::connect(address).await.map_err(io_error)?;
        stream.write_all(&raw).await.map_err(io_error)?;
        stream.shutdown().await.map_err(io_error)
    };
    let server = async {
        let (mut stream, _) = listener.accept().await.map_err(io_error)?;
        read_http_request(&mut stream).await
    };
    let (sent, parsed) = tokio::join!(client, server);
    sent?;
    parsed
}

#[tokio::test]
async fn http_framing_rejects_ambiguous_lengths_and_oversized_terminated_headers()
-> Result<(), GatewayError> {
    for request in [
        "POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_string(),
        "POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_string(),
        format!(
            "POST /mcp HTTP/1.1\r\nX-Padding: {}\r\n\r\n",
            "a".repeat(MAX_HTTP_HEADER_BYTES)
        ),
        "POST /mcp HTTP/1.1 EXTRA\r\n\r\n".to_string(),
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\n \t\r\nContent-Length: 2\r\n\r\n{}".to_string(),
    ] {
        assert!(parse_wire_request(request.into_bytes()).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn listener_survives_slow_malformed_and_disconnected_clients()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let live_writer = LocalCandidateLiveWriter;
    let live_config = LiveTradingConfig::default();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let config = RemoteMcpConfig {
        bind_address: address.to_string(),
        ..RemoteMcpConfig::default()
    };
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
        jwks_url: url::Url::parse("https://issuer.example/jwks")?,
        jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
        rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(&config),
    };
    let cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
    let clients = async {
        // A closed peer must not terminate the listener's accept loop.
        drop(TcpStream::connect(address).await?);
        for incomplete in [
            b"POST /mcp HTTP/1.1\r\n".as_slice(),
            b"POST /mcp HTTP/1.1\r\nContent-Length: 100\r\n\r\n{}".as_slice(),
        ] {
            let mut slow = TcpStream::connect(address).await?;
            slow.write_all(incomplete).await?;
            let mut response = Vec::new();
            tokio::time::timeout(Duration::from_millis(500), slow.read_to_end(&mut response))
                .await??;
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 408"));
        }
        for (request, status) in [
            ("GET /mcp HTTP/1.1\r\nAccept: text/event-stream\r\n\r\n".to_string(),405),
            ("POST /mcp HTTP/1.1\r\nMCP-Protocol-Version: 2099-01-01\r\nContent-Length: 0\r\n\r\n".to_string(),400),
            ("POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_string(), 400),
            ("GET /.well-known/oauth-protected-resource HTTP/1.1\r\nOrigin: https://attacker.example\r\n\r\n".to_string(), 403),
            ("POST /mcp HTTP/1.1\r\nContent-Length: 2\r\n\r\n[]".to_string(), 400),
            ("GET /.well-known/oauth-protected-resource HTTP/1.1\r\n\r\n".to_string(), 200),
            (format!("GET /.well-known/oauth-protected-resource HTTP/1.1\r\nOrigin: http://localhost:{}\r\n\r\n", address.port()), 200),
        ] {
            let mut stream = TcpStream::connect(address).await?;
            stream.write_all(request.as_bytes()).await?;
            let mut response = Vec::new();
            tokio::time::timeout(Duration::from_millis(500), stream.read_to_end(&mut response)).await??;
            assert!(String::from_utf8_lossy(&response).starts_with(&format!("HTTP/1.1 {status}")), "{}", String::from_utf8_lossy(&response));
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    tokio::select! {
        result = serve_http_listener(&runtime, &cache, listener,
            HttpConnectionTimeouts {read:Duration::from_millis(30), write:Duration::from_millis(30)}) => {
            result?;
            Err("listener exited after client failure".into())
        }
        result = clients => result,
    }
}

#[tokio::test(start_paused = true)]
async fn slow_http_reader_cannot_hold_a_response_write_forever()
-> Result<(), Box<dyn std::error::Error>> {
    // Allow the header and part of the body through, then apply deterministic
    // backpressure independent of the platform's TCP send buffer.
    const CAPACITY: usize = 128;
    let (mut client, mut stream) = tokio::io::duplex(CAPACITY);
    let deadline = Duration::from_millis(25);
    let start = tokio::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        write_http_response_with_timeout(
            &mut stream,
            HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: vec![b'x'; CAPACITY * 2],
            },
            deadline,
        ),
    )
    .await?;
    assert_eq!(
        result.err().map(|error| error.code),
        Some(ErrorCode::BrokerBackendUnavailable)
    );
    assert!(start.elapsed() >= deadline);
    drop(stream);
    let mut partial = Vec::new();
    client.read_to_end(&mut partial).await?;
    assert_eq!(partial.len(), CAPACITY);
    assert!(partial.starts_with(b"HTTP/1.1 200 OK\r\n"));
    assert!(partial.ends_with(b"xxx"));
    Ok(())
}

#[test]
fn malformed_jsonrpc_envelopes_and_foreign_origins_are_rejected() {
    for body in [
        json!([]),
        json!({}),
        json!({"jsonrpc":"1.0","id":1,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":null,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":true,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":[]}),
    ] {
        assert!(!valid_jsonrpc_request(&body));
    }
    let config = RemoteMcpConfig::default();
    for origin in [
        "null",
        "https://attacker.example",
        "http://localhost.attacker.example",
        "http://localhost:9999",
        "http://localhost:8080/path",
    ] {
        assert!(!http_origin_allowed(
            &config,
            &BTreeMap::from([("origin".to_string(), origin.to_string())])
        ));
    }
}

#[tokio::test]
async fn http_transport_applies_rate_limit_before_routing() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let live_writer = LocalCandidateLiveWriter;
    let live_config = LiveTradingConfig::default();
    let jwks_url =
        url::Url::parse("https://auth.example.com/.well-known/jwks.json").map_err(|_| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "test JWKS URL did not parse",
                false,
                None,
            )
        })?;
    let config = RemoteMcpConfig {
        jwks_url: Some(jwks_url.clone()),
        ..RemoteMcpConfig::default()
    };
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
    let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
    let headers = std::collections::BTreeMap::from([(
        "x-forwarded-for".to_string(),
        "203.0.113.10".to_string(),
    )]);

    for _ in 0..120 {
        let response = handle_http_request(
            &runtime,
            &jwks_cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                headers: headers.clone(),
                body: b"not-json".to_vec(),
            },
        )
        .await;
        assert_eq!(response.status, 400);
    }

    let response = handle_http_request(
        &runtime,
        &jwks_cache,
        ParsedHttpRequest {
            method: "POST".to_string(),
            path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
            headers,
            body: b"not-json".to_vec(),
        },
    )
    .await;
    assert_eq!(response.status, 429);
    Ok(())
}

#[tokio::test]
async fn http_transport_uses_configured_rate_limit() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let live_writer = LocalCandidateLiveWriter;
    let live_config = LiveTradingConfig::default();
    let jwks_url =
        url::Url::parse("https://auth.example.com/.well-known/jwks.json").map_err(|_| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "test JWKS URL did not parse",
                false,
                None,
            )
        })?;
    let config = RemoteMcpConfig {
        jwks_url: Some(jwks_url.clone()),
        rate_limit_max_requests: 2,
        rate_limit_window_seconds: 60,
        ..RemoteMcpConfig::default()
    };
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
    let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
    let headers = std::collections::BTreeMap::from([(
        "x-forwarded-for".to_string(),
        "203.0.113.20".to_string(),
    )]);

    for _ in 0..2 {
        let response = handle_http_request(
            &runtime,
            &jwks_cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                headers: headers.clone(),
                body: b"not-json".to_vec(),
            },
        )
        .await;
        assert_eq!(response.status, 400);
    }

    let response = handle_http_request(
        &runtime,
        &jwks_cache,
        ParsedHttpRequest {
            method: "POST".to_string(),
            path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
            headers,
            body: b"not-json".to_vec(),
        },
    )
    .await;
    assert_eq!(response.status, 429);
    Ok(())
}

#[test]
fn http_connection_limit_rejects_when_active_count_reaches_configured_cap() {
    let config = RemoteMcpConfig {
        max_connections: 2,
        ..RemoteMcpConfig::default()
    };

    assert!(!http_connection_limit_reached(&config, 1));
    assert!(http_connection_limit_reached(&config, 2));

    let response = http_connection_limit_response(&config);
    assert_eq!(response.status, 503);
    let body: serde_json::Value =
        serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null);
    assert_eq!(
        body.get("error").and_then(serde_json::Value::as_str),
        Some("connection_limit_reached")
    );
    assert_eq!(
        body.get("max_connections")
            .and_then(serde_json::Value::as_u64),
        Some(2)
    );
}

#[tokio::test]
async fn http_connection_poller_does_not_wait_for_earlier_pending_connection()
-> Result<(), GatewayError> {
    let mut connections: Vec<HttpConnectionFuture<'_>> = vec![
        Box::pin(async { std::future::pending::<Result<(), GatewayError>>().await }),
        Box::pin(async { Ok(()) }),
    ];

    tokio::time::timeout(
        std::time::Duration::from_millis(100),
        poll_one_http_connection(&mut connections),
    )
    .await
    .map_err(|_| {
        GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "HTTP connection poller waited on a pending connection",
            true,
            None,
        )
    })??;

    assert_eq!(connections.len(), 1);
    Ok(())
}

#[tokio::test]
async fn wire_replies_for_missing_routes_and_exhausted_quotas_are_self_delimiting()
-> Result<(), Box<dyn std::error::Error>> {
    for (status, reason) in [
        (404, "Not Found"),
        (429, "Too Many Requests"),
        (503, "Service Unavailable"),
    ] {
        let response = http_json_response(status, json!({"error":"unavailable"}));
        let mut bytes = vec![];
        write_http_response(&mut bytes, response).await?;
        let rendered = String::from_utf8(bytes)?;
        let (headers, body) = rendered.split_once("\r\n\r\n").ok_or("missing headers")?;
        assert!(headers.starts_with(&format!("HTTP/1.1 {status} {reason}\r\n")));
        assert!(headers.contains("connection: close"));
        assert!(headers.contains(&format!("content-length: {}", body.len())));
        assert_eq!(serde_json::from_str::<Value>(body)?["error"], "unavailable");
    }
    Ok(())
}
