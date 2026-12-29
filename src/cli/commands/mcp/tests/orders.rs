use super::*;

#[tokio::test]
async fn an_existing_mcp_runtime_observes_operator_gate_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let scopes = ScopeSet::read_only([crate::internal::auth::HEALTH_READ])?;
    let config = LiveTradingConfig::default();
    let runtime = StdioToolRuntime {
        backend: &backend,
        audit_writer: &audit,
        scopes: &scopes,
        user_id: LocalUserId::from_static("operator"),
        request_id: Some(crate::internal::domain::RequestId::new()),
        session_id: SessionId::new(),
        live_config: &config,
        live_writer: &LocalCandidateLiveWriter,
        live_limit_policy: None,
        paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
        paper_trading_config: &crate::internal::config::PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![crate::internal::domain::AccountId::from_static("DU1234567")],
        },
        simulate_paper_groups: true,
        enable_paper_simulation: false,
    };
    let request = json!({"params":{"name":"ibkr_kill_switch_status","arguments":{}}});
    assert_eq!(call_tool(&runtime, &request).await?["state"], "closed");
    audit
        .set_live_kill_switch(&crate::cli::commands::orders_live::kill_switch(true))
        .await?;
    assert_eq!(call_tool(&runtime, &request).await?["state"], "open");
    audit
        .set_live_kill_switch(&crate::cli::commands::orders_live::kill_switch(false))
        .await?;
    assert_eq!(call_tool(&runtime, &request).await?["state"], "closed");
    Ok(())
}

#[tokio::test]
async fn mcp_approval_refusals_are_not_classified_as_execution_failures() -> Result<(), GatewayError>
{
    use crate::internal::audit::{AuditDecision, AuditEventType};
    let writer = test_writer().await?;
    let context = crate::internal::mcp::audit::McpAuditContext {
        user_id: LocalUserId::from_static("mcp-test"),
        request_id: RequestId::new(),
        session_id: SessionId::new(),
        account_id_hash: None,
        input_hash: "test".into(),
    };
    for code in [
        ErrorCode::ApprovalPreviewMismatch,
        ErrorCode::ApprovalConsumed,
    ] {
        let result = Err(GatewayError::new(code, "Refused", false, None));
        record_mcp_tool_audit(
            &writer,
            &context,
            "ibkr_paper_order_submit",
            ORDERS_PAPER_SUBMIT,
            Some(&result),
        )
        .await?;
        let tail = writer.tail_verified(AuditTailRequest::new(1)).await?;
        let event = &tail.events[0].event;
        assert_eq!(event.error_code, Some(code));
        assert_eq!(event.event_type, AuditEventType::ToolRefused);
        assert_eq!(event.decision, AuditDecision::Refuse);
        assert_eq!(event.result_status, AuditResultStatus::Refused);
    }
    Ok(())
}

#[tokio::test]
async fn transport_audit_records_call_and_result_with_identity_and_hashes()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::read_only([crate::internal::auth::PORTFOLIO_READ])?;
    let request = json!({"jsonrpc":"2.0", "id":42, "method":"tools/call",
        "params":{"name":"ibkr_account_summary", "arguments":{"account_id":"DU1234567"}}});
    let response = stdio_request(&backend, &writer, &scopes, &request)
        .await
        .ok_or("response")?;
    assert!(response.get("result").is_some());
    let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
    assert_eq!(tail.events.len(), 2);
    let completed = &tail.events[0].event;
    let called = &tail.events[1].event;
    assert_eq!(
        called.event_type,
        crate::internal::audit::AuditEventType::ToolCalled
    );
    assert_eq!(
        completed.event_type,
        crate::internal::audit::AuditEventType::ToolCompleted
    );
    assert_eq!(called.user_id.as_str(), "mcp-test");
    assert_eq!(called.user_id, completed.user_id);
    assert_eq!(called.session_id, completed.session_id);
    assert_eq!(called.request_id, completed.request_id);
    assert_eq!(
        called.account_id_hash,
        Some(writer.compute_account_id_hash("DU1234567")?)
    );
    assert_eq!(called.account_id_hash, completed.account_id_hash);
    assert!(called.input_hash.is_some());
    assert_eq!(called.input_hash, completed.input_hash);
    assert!(called.output_hash.is_none());
    assert!(completed.output_hash.is_some());
    assert!(!serde_json::to_string(&tail)?.contains("synthetic-input-secret"));
    Ok(())
}

#[tokio::test]
async fn unavailable_audit_refuses_before_preview_side_effect()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = test_writer().await?;
    let pool = writer.test_pool();
    sqlx_core::query::query("DROP TABLE audit_events")
        .execute(pool)
        .await?;
    let backend = fake_backend();
    let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;
    let response = stdio_request(&backend, &writer, &scopes, &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":"ibkr_order_preview", "arguments":{"account_id":"DU1234567", "symbol":"AAPL", "side":"buy", "quantity":"1", "order_type":"limit", "time_in_force":"day", "limit_price":"100"}}})).await.ok_or("response")?;
    assert!(response.get("error").is_some());
    let (count,): (i64,) =
        sqlx_core::query_as::query_as("SELECT COUNT(*) FROM order_preview_records")
            .fetch_one(pool)
            .await?;
    assert_eq!(
        count, 0,
        "preview was persisted before the audit precondition"
    );
    Ok(())
}

#[tokio::test]
async fn tools_call_validates_schema_before_preview_side_effects()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;
    let base = json!({"account_id":"DU1234567", "symbol":"AAPL", "side":"buy", "quantity":"1",
        "order_type":"limit", "time_in_force":"day", "limit_price":"100"});
    for (field, value) in [
        ("unknown_flag", json!(true)),
        ("quantity", json!(1)),
        ("limit_price", json!(100)),
        ("time_in_force", json!("ioc")),
        ("quantity", json!("abc")),
    ] {
        let mut args = base.clone();
        args[field] = value;
        let response = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{"name":"ibkr_order_preview", "arguments":args}}),
        )
        .await
        .ok_or("response")?;
        assert!(
            response.get("error").is_some(),
            "accepted malformed {field}"
        );
    }
    let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
    assert_eq!(
        tail.events
            .iter()
            .filter(|record| record.event.result_status == AuditResultStatus::Completed)
            .count(),
        0
    );
    // The request still has a received and terminal audit event for every refusal.
    assert_eq!(tail.events.len(), 10);
    Ok(())
}

#[tokio::test]
async fn tools_call_routes_order_preview_and_paper_submit() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::local_with_paper([
        HEALTH_READ,
        ORDERS_PREVIEW,
        APPROVALS_CREATE,
        ORDERS_PAPER_SUBMIT,
    ])?;
    let Some(preview_response) = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "ibkr_order_preview",
                "arguments": {
                    "account_id": "DU1234567",
                    "symbol": "AAPL",
                    "side": "buy",
                    "quantity": "1",
                    "order_type": "limit",
                    "limit_price": "100",
                    "time_in_force": "day"
                }
            }
        }),
    )
    .await
    else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/call did not produce a preview response",
            false,
            None,
        ));
    };
    let preview_payload = mcp_text_payload(&preview_response)?;
    let Some(preview_id) = preview_payload["preview_id"].as_str() else {
        return Err(GatewayError::new(
            ErrorCode::OutputUnsafe,
            "preview response did not include preview_id",
            false,
            None,
        ));
    };
    let _preview_id = OrderPreviewId::parse(preview_id)?;

    let Some(approval_response) = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "ibkr_approvals_create",
                "arguments": {
                    "account_id": "DU1234567",
                    "preview_id": preview_id,
                    "ttl_seconds": 300
                }
            }
        }),
    )
    .await
    else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/call did not produce an approval response",
            false,
            None,
        ));
    };
    let approval_payload = mcp_text_payload(&approval_response)?;
    let Some(approval_id) = approval_payload["approval_id"].as_str() else {
        return Err(GatewayError::new(
            ErrorCode::OutputUnsafe,
            "approval response did not include approval_id",
            false,
            None,
        ));
    };

    let Some(submit_response) = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "ibkr_paper_order_submit",
                "arguments": {
                    "account_id": "DU1234567",
                    "approval_id": approval_id,
                    "idempotency_key": "mcp-paper-submit-key"
                }
            }
        }),
    )
    .await
    else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/call did not produce a paper submit response",
            false,
            None,
        ));
    };
    let submit_payload = mcp_text_payload(&submit_response)?;
    assert_eq!(submit_payload["broker_order_id"], "paper-order-local");
    Ok(())
}

#[tokio::test]
async fn approvals_create_requires_existing_preview() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::local_with_paper([APPROVALS_CREATE])?;
    let response = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": {
                "name": "ibkr_approvals_create",
                "arguments": {
                    "account_id": "DU1234567",
                    "preview_id": OrderPreviewId::new().as_uuid().to_string(),
                    "ttl_seconds": 300
                }
            }
        }),
    )
    .await
    .ok_or_else(|| {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/call did not produce an approval refusal response",
            false,
            None,
        )
    })?;

    assert_eq!(response["result"]["isError"], true);
    let message = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("PaperApprovalRequired"));
    let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
    assert_eq!(tail.events.len(), 2);
    assert_eq!(
        tail.events[0].event.error_code,
        Some(ErrorCode::PaperApprovalRequired)
    );
    Ok(())
}

#[tokio::test]
async fn tools_call_denies_missing_scope_before_backend_and_audits() -> Result<(), GatewayError> {
    let writer = test_writer().await?;
    let backend = fake_backend();
    let scopes = ScopeSet::read_only([HEALTH_READ])?;
    let Some(response) = stdio_request(
        &backend,
        &writer,
        &scopes,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "ibkr_accounts_list",
                "arguments": {}
            }
        }),
    )
    .await
    else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "tools/call did not produce a response",
            false,
            None,
        ));
    };

    assert!(response.get("error").is_some());
    let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
    assert_eq!(tail.events.len(), 2);
    let event = &tail.events[0].event;
    assert_eq!(event.tool_name.as_deref(), Some("ibkr_accounts_list"));
    assert_eq!(event.scopes, vec![ACCOUNTS_READ.to_string()]);
    assert_eq!(event.error_code, Some(ErrorCode::AuthMissingScope));
    assert_eq!(
        event.event_type,
        crate::internal::audit::AuditEventType::ToolDeniedScope
    );
    Ok(())
}
