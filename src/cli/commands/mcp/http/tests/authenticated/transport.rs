use super::super::super::wire::find_header_end;
use super::*;

#[tokio::test]
async fn public_http_serve_binds_handles_metadata_and_preserves_a_closed_gate()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = Harness::new().await?;
    let reserved = TcpListener::bind("127.0.0.1:0").await?;
    let address = reserved.local_addr()?;
    harness.remote.bind_address = address.to_string();
    let mut options = McpServeOptions {
        transport: "http",
        describe: false,
        enable_remote_mcp: true,
        bind: &harness.remote.bind_address,
        remote_mcp_config: &harness.remote,
        json: true,
        live_reconciler_interval_seconds: 5,
        open_live_kill_switch: true,
        live_limit_policy: Some(&harness.policy),
        paper_writer: &LocalCandidatePaperWriter,
        paper_trading_config: &harness.paper,
        simulate_paper_groups: false,
        enable_paper_simulation: false,
    };
    harness.live.enabled = true;
    let health = ScopeSet::read_only([crate::internal::auth::HEALTH_READ])?;
    let err = serve(
        &harness.backend,
        &harness.audit,
        &health,
        &harness.live,
        &LocalCandidateLiveWriter,
        McpServeOptions { ..options },
    )
    .await
    .err()
    .ok_or("startup opened gate")?;
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(!harness.audit.live_kill_switch().await?.is_open());
    options.open_live_kill_switch = false;
    // Binding errors are reported without replacing the already-open listener.
    let error = serve_http(
        &harness.backend,
        &harness.audit,
        &harness.live,
        &LocalCandidateLiveWriter,
        &options,
        &harness.remote,
    )
    .await
    .err()
    .ok_or("second bind succeeded")?;
    assert_eq!(error.code, ErrorCode::BrokerBackendUnavailable);
    drop(reserved);
    harness.live.enabled = true;
    let clients = async {
        let mut connected = None;
        for _ in 0..100 {
            if let Ok(stream) = TcpStream::connect(address).await {
                connected = Some(stream);
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let mut stream = connected.ok_or("HTTP listener did not bind")?;
        stream
            .write_all(
                b"GET /.well-known/oauth-protected-resource HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
            .await?;
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response)).await??;
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200"));
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    tokio::select! {
        result=serve(&harness.backend,&harness.audit,&harness.scopes,&harness.live,&LocalCandidateLiveWriter,options)=>{result?;return Err("listener exited unexpectedly".into());}
        result=clients=>result?,
    }
    assert!(!harness.audit.live_kill_switch().await?.is_open());
    let missing = RemoteMcpConfig::default();
    let options = McpServeOptions {
        transport: "http",
        describe: false,
        enable_remote_mcp: true,
        bind: "127.0.0.1:0",
        remote_mcp_config: &missing,
        json: false,
        live_reconciler_interval_seconds: 5,
        open_live_kill_switch: false,
        live_limit_policy: Some(&harness.policy),
        paper_writer: &LocalCandidatePaperWriter,
        paper_trading_config: &harness.paper,
        simulate_paper_groups: false,
        enable_paper_simulation: false,
    };
    assert_eq!(
        serve_http(
            &harness.backend,
            &harness.audit,
            &harness.live,
            &LocalCandidateLiveWriter,
            &options,
            &missing
        )
        .await
        .err()
        .ok_or("missing discovery accepted")?
        .code,
        ErrorCode::ConfigInvalid
    );
    Ok(())
}

#[tokio::test]
async fn raw_http_parser_rejects_truncated_invalid_and_oversized_frames()
-> Result<(), Box<dyn std::error::Error>> {
    for (raw, expected) in [
        (Vec::new(), "ended before headers"),
        (b"\r\n\r\n".to_vec(), "line is missing"),
        (b"GET\r\n\r\n".to_vec(), "path is missing"),
        (
            b"GET http://attacker.example/mcp HTTP/1.1\r\n\r\n".to_vec(),
            "line is invalid",
        ),
        (b"GET /mcp HTTP/2.0\r\n\r\n".to_vec(), "line is invalid"),
        (
            b"GET /mcp HTTP/1.1\r\n\xff: abc\r\n\r\n".to_vec(),
            "not UTF-8",
        ),
        (
            b"GET /mcp HTTP/1.1\r\ninvalid-header\r\n\r\n".to_vec(),
            "header is malformed",
        ),
        (
            b"GET /mcp HTTP/1.1\r\n bad: value\r\n\r\n".to_vec(),
            "header is invalid",
        ),
        (
            b"GET /mcp HTTP/1.1\r\nX-Test: value\x01\r\n\r\n".to_vec(),
            "header is invalid",
        ),
        (
            b"POST /mcp HTTP/1.1\r\nContent-Length: +2\r\n\r\n{}".to_vec(),
            "content-length is invalid",
        ),
        (
            b"POST /mcp HTTP/1.1\r\nContent-Length: 999999999999999999999999999999999\r\n\r\n"
                .to_vec(),
            "content-length is invalid",
        ),
        (
            format!(
                "POST /mcp HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                MAX_HTTP_BODY_BYTES + 1
            )
            .into_bytes(),
            "body is too large",
        ),
        (
            b"POST /mcp HTTP/1.1\r\nContent-Length: 3\r\n\r\n{}".to_vec(),
            "body ended early",
        ),
        (
            format!(
                "GET /mcp HTTP/1.1\r\nX-Padding: {}",
                "x".repeat(MAX_HTTP_HEADER_BYTES)
            )
            .into_bytes(),
            "headers are too large",
        ),
    ] {
        let error = parse_wire_request(raw)
            .await
            .err()
            .ok_or("malformed frame accepted")?;
        assert!(
            error.message.contains(expected),
            "expected {expected}, got {}",
            error.message
        );
    }
    let body = vec![b'a'; 3000];
    let mut raw = format!(
        "POST /mcp?cursor=1 HTTP/1.0\r\nContent-Length: {}\r\nX-Test: value\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(&body);
    let parsed = parse_wire_request(raw).await?;
    assert_eq!(parsed.path, "/mcp");
    assert_eq!(parsed.body, body);
    assert_eq!(parsed.headers["x-test"], "value");
    Ok(())
}

#[test]
fn origins_accept_only_configured_resource_or_the_matching_loopback_port()
-> Result<(), Box<dyn std::error::Error>> {
    let config = RemoteMcpConfig {
        bind_address: "127.0.0.1:8080".to_string(),
        resource: Some(url::Url::parse("https://gateway.example/mcp")?),
        ..RemoteMcpConfig::default()
    };
    for origin in [
        "https://gateway.example",
        "http://localhost:8080",
        "http://127.0.0.1:8080",
    ] {
        assert!(http_origin_allowed(
            &config,
            &BTreeMap::from([("origin".to_string(), origin.to_string())])
        ));
    }
    for origin in [
        "not-a-url",
        "ftp://localhost:8080",
        "http://alice@localhost:8080",
        "http://alice:password@localhost:8080",
        "http://localhost:8080?secret=1",
        "http://localhost:8080#fragment",
        "http://localhost:8080/not-origin",
    ] {
        assert!(
            !http_origin_allowed(
                &config,
                &BTreeMap::from([("origin".to_string(), origin.to_string())])
            ),
            "{origin}"
        );
    }
    let invalid_bind = RemoteMcpConfig {
        bind_address: "not-a-socket".to_string(),
        ..config
    };
    assert!(!http_origin_allowed(
        &invalid_bind,
        &BTreeMap::from([("origin".to_string(), "http://localhost:8080".to_string())])
    ));
    Ok(())
}

async fn raw_exchange(
    address: std::net::SocketAddr,
    request: Vec<u8>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(address).await?;
    stream.write_all(&request).await?;
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response)).await??;
    Ok(response)
}

#[tokio::test]
async fn real_http_wire_authenticates_dispatches_and_returns_empty_notification_responses()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let runtime = harness.http()?;
    let cache = cached_keys(&harness)?;
    let headers = signed_headers(json!({}))?;
    let authorization = headers.get("authorization").ok_or("authorization")?;
    let request_id = RequestId::new();
    let clients = async {
        let body=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_health","arguments":{}}}).to_string();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: {authorization}\r\nOrigin: https://gateway.example\r\nMCP-Protocol-Version: 2025-11-25\r\nX-Request-Id: {}\r\nContent-Length: {}\r\n\r\n{body}",
            request_id.as_uuid(),
            body.len()
        );
        let response = raw_exchange(address, request.into_bytes()).await?;
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200"));
        let boundary = find_header_end(&response).ok_or("HTTP headers")? + 4;
        let payload: Value = serde_json::from_slice(&response[boundary..])?;
        assert_eq!(
            payload["result"]["structuredContent"]["data"]["gateway"],
            "ok"
        );
        let response=raw_exchange(address,format!("POST /mcp HTTP/1.1\r\nAuthorization: Bearer synthetic-invalid-token\r\nContent-Length: {}\r\n\r\n{body}",body.len()).into_bytes()).await?;
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 401"));
        assert!(!String::from_utf8_lossy(&response).contains("synthetic-invalid-token"));
        for body in [
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}),
        ] {
            let body = body.to_string();
            let request = format!(
                "POST /mcp HTTP/1.1\r\nAuthorization: {authorization}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let response = raw_exchange(address, request.into_bytes()).await?;
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 202"));
            assert_eq!(
                response.len(),
                find_header_end(&response).ok_or("headers")? + 4
            );
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    tokio::select! {
        result=serve_http_listener(&runtime,&cache,listener,HttpConnectionTimeouts::default())=>{result?;return Err("HTTP listener exited early".into());}
        result=clients=>result?,
    }
    let events = harness
        .audit
        .tail_verified(AuditTailRequest::new(20))
        .await?;
    let correlated = events
        .events
        .iter()
        .filter(|row| row.event.request_id == request_id)
        .collect::<Vec<_>>();
    assert_eq!(correlated.len(), 3);
    assert!(
        correlated
            .iter()
            .all(|row| row.event.user_id.as_str() == "https://issuer.example/:regression-caller")
    );
    Ok(())
}

#[tokio::test]
async fn saturated_listener_refuses_new_clients_and_recovers_its_slot_after_disconnect()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = Harness::new().await?;
    harness.remote.max_connections = 1;
    let runtime = harness.http()?;
    let cache = cached_keys(&harness)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let clients = async {
        let mut held = TcpStream::connect(address).await?;
        held.write_all(b"GET /.well-known/oauth-protected-resource HTTP/1.1\r\n")
            .await?;
        let request = b"GET /.well-known/oauth-protected-resource HTTP/1.1\r\n\r\n".to_vec();
        let mut refused = TcpStream::connect(address).await?;
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), refused.read_to_end(&mut response)).await??;
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 503"));
        held.shutdown().await?;
        let mut disconnected = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), held.read_to_end(&mut disconnected)).await??;
        assert!(String::from_utf8_lossy(&disconnected).starts_with("HTTP/1.1 400"));
        let recovered = raw_exchange(address, request).await?;
        assert!(
            String::from_utf8_lossy(&recovered).starts_with("HTTP/1.1 200"),
            "disconnected client retained its connection slot"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    tokio::select! {
        result=serve_http_listener(&runtime,&cache,listener,HttpConnectionTimeouts::default())=>{result?;Err("listener exited during saturation".into())}
        result=clients=>result,
    }
}
