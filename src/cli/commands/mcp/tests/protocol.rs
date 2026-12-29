use super::*;

#[tokio::test]
async fn common_maintenance_ticks_refresh_session_and_reconcile_orders_without_sleep()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    writer
        .upsert_live_order_pending(&crate::internal::orders::LiveOrderLifecycleRecord {
            account_id: crate::internal::domain::AccountId::from_static("DU1234567"),
            broker_order_id: crate::internal::domain::BrokerOrderId::from_static("123"),
            status: crate::internal::orders::LiveOrderLifecycleStatus::Submitted,
            notional: None,
            execution_correlation: None,
            updated_at: OffsetDateTime::now_utc(),
        })
        .await?;
    let report = run_reconciliation_tick(&backend, &writer).await?;
    assert_eq!(report.scanned, 1);
    assert_eq!(report.transitions, 1);
    assert_eq!(
        writer.pending_live_orders().await?[0].last_status,
        crate::internal::orders::LiveOrderLifecycleStatus::Open
    );
    let session = run_keepalive_tick(&backend, &writer).await?;
    assert_eq!(
        session.status,
        crate::internal::domain::BrokerSessionVisibility::Usable
    );
    assert!(session.last_keepalive_at.is_some());
    let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
    assert_eq!(
        tail.events[0].event.event_type,
        crate::internal::audit::AuditEventType::BackendSessionChecked
    );
    assert_eq!(tail.events[0].event.user_id.as_str(), "mcp-maintenance");
    assert_eq!(
        tail.events[0].event.request_id,
        tail.events[1].event.request_id
    );
    assert_eq!(BROKER_KEEPALIVE_INTERVAL, Duration::from_secs(60));
    Ok(())
}

#[tokio::test]
async fn cancelled_stdio_read_keeps_partial_bytes_and_enforces_frame_limit()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut writer, reader) = tokio::io::duplex(128);
    let mut reader = tokio::io::BufReader::new(reader);
    let mut buffer = Vec::new();
    writer.write_all(b"{\"jsonrpc\":").await?;
    tokio::select! {
        biased;
        result = read_bounded_stdio_frame(&mut reader, &mut buffer) => { result?; return Err("partial frame unexpectedly completed".into()); }
        _ = std::future::ready(()) => {}
    }
    assert_eq!(buffer, b"{\"jsonrpc\":");
    writer
        .write_all(b"\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .await?;
    let frame = read_bounded_stdio_frame(&mut reader, &mut buffer)
        .await?
        .ok_or("frame")?;
    let request: Value = serde_json::from_slice(&frame)?;
    assert!(valid_jsonrpc_request(&request));
    assert!(buffer.is_empty());
    let mut oversized = tokio::io::BufReader::new(std::io::Cursor::new(vec![
        b'a';
        MAX_STDIO_FRAME_BYTES
            + 100
    ]));
    assert!(
        read_bounded_stdio_frame(&mut oversized, &mut buffer)
            .await
            .is_err()
    );
    assert_eq!(buffer.len(), MAX_STDIO_FRAME_BYTES + 1);
    Ok(())
}

#[tokio::test]
async fn initialize_negotiates_supported_versions_and_falls_back_consistently()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::read_only([HEALTH_READ])?;
    for version in SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .copied()
        .chain(["2099-01-01"])
    {
        let response = stdio_request(&backend, &writer, &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":version}}))
            .await.ok_or("initialize response")?;
        let expected = if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
            version
        } else {
            DEFAULT_PROTOCOL_VERSION
        };
        assert_eq!(response["result"]["protocolVersion"], expected);
    }
    let invalid = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{}}),
    )
    .await
    .ok_or("invalid response")?;
    assert_eq!(invalid["error"]["code"], -32602);
    let malformed = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({"jsonrpc":"1.0", "id":1, "method":"tools/list"}),
    )
    .await
    .ok_or("malformed response")?;
    assert_eq!(malformed["error"]["code"], -32600);
    let ping = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({"jsonrpc":"2.0", "id":1, "method":"ping"}),
    )
    .await
    .ok_or("ping response")?;
    assert_eq!(ping["result"], json!({}));
    Ok(())
}

#[test]
fn business_error_hints_never_repeat_credentials_or_local_paths() {
    for action in [
        "Bearer synthetic-private",
        "/home/synthetic-private/ibkr",
        "refresh_token synthetic-private",
    ] {
        let error = GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "Broker unavailable",
            true,
            Some(action.to_string()),
        );
        let response = tool_failure_response(json!(1), error.into());
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(response["result"]["_meta"]["retryable"], true);
        assert!(response["result"]["_meta"]["user_action"].is_null());
        assert!(!response.to_string().contains("synthetic-private"));
    }
}

#[tokio::test]
async fn mcp_distinguishes_protocol_errors_from_business_and_broker_failures()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::local_with_paper([
        HEALTH_READ,
        crate::internal::auth::MARKETDATA_READ,
        ORDERS_PREVIEW,
        APPROVALS_CREATE,
        crate::internal::auth::PORTFOLIO_READ,
    ])?;
    for (name, arguments) in [
        ("synthetic_unknown_tool", json!({})),
        ("ibkr_order_submit", json!({})),
        (
            "ibkr_order_preview",
            json!({"account_id":"DU1234567", "quantity":2}),
        ),
    ] {
        let response = stdio_request(&backend, &writer, &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name, "arguments":arguments}})).await.ok_or("response")?;
        assert_eq!(response["error"]["code"], -32602, "{name}");
        assert!(response.get("result").is_none());
    }
    for (name, arguments, code) in [
        (
            "ibkr_contract_resolve",
            json!({"symbol":"AMBIG"}),
            "InputAmbiguousContract",
        ),
        (
            "ibkr_approvals_create",
            json!({"account_id":"DU1234567", "preview_id":OrderPreviewId::new().as_uuid().to_string()}),
            "PaperApprovalRequired",
        ),
    ] {
        let response = stdio_request(&backend, &writer, &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name, "arguments":arguments}})).await.ok_or("response")?;
        assert!(response.get("error").is_none(), "{response}");
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(response["result"]["_meta"]["retryable"], false);
        if name == "ibkr_approvals_create" {
            let action = response["result"]["_meta"]["user_action"]
                .as_str()
                .ok_or("user action")?;
            assert!(action.contains("ibkr_order_preview"));
            assert!(
                response["result"]["content"][0]["text"]
                    .as_str()
                    .ok_or("text")?
                    .contains(action)
            );
        }
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .ok_or("text")?
                .contains(code)
        );
    }
    let unavailable = FakeBackend::new(FakeFixtureStore::new(
        "/home/synthetic-broker-error-private-path",
    ));
    let response = stdio_request(&unavailable, &writer, &scopes,
        &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"ibkr_account_summary", "arguments":{"account_id":"DU1234567"}}})).await.ok_or("response")?;
    assert_eq!(response["result"]["isError"], true);
    assert!(response.get("error").is_none());
    assert!(!serde_json::to_string(&response)?.contains("synthetic-broker-error-private-path"));
    Ok(())
}

#[tokio::test]
async fn tools_list_only_advertises_locally_enabled_scopes() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::read_only([HEALTH_READ])?;
    let Some(response) = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list"
        }),
    )
    .await
    else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/list did not produce a response",
            false,
            None,
        ));
    };

    let Some(tools) = response["result"]["tools"].as_array() else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/list did not return an array",
            false,
            None,
        ));
    };
    let names = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();

    assert!(names.contains(&"ibkr_health"));
    assert!(!names.contains(&"ibkr_accounts_list"));
    assert!(!names.contains(&"ibkr_order_preview"));
    Ok(())
}

#[tokio::test]
async fn tools_list_advertises_preview_when_scope_is_enabled() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::local_with_preview([HEALTH_READ, ORDERS_PREVIEW])?;
    let Some(response) = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/list"
        }),
    )
    .await
    else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/list did not produce a response",
            false,
            None,
        ));
    };

    let Some(tools) = response["result"]["tools"].as_array() else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/list did not return an array",
            false,
            None,
        ));
    };
    let names = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();

    assert!(names.contains(&"ibkr_health"));
    assert!(names.contains(&"ibkr_order_preview"));
    Ok(())
}

#[tokio::test]
async fn valid_notifications_have_no_stdio_response() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::read_only([HEALTH_READ])?;
    for method in [
        "notifications/initialized",
        "notifications/cancelled",
        "notifications/progress",
        "notifications/custom",
    ] {
        let response = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"2.0","method":method,"params":{"requestId":1}}),
        )
        .await;
        assert!(response.is_none(), "{method} returned {response:?}");
    }
    let invalid = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({"jsonrpc":"2.0","id":9,"method":"notifications/cancelled"}),
    )
    .await;
    assert_eq!(
        invalid.map(|value| value["error"]["code"].clone()),
        Some(json!(-32600))
    );
    Ok(())
}
