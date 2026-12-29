#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    audit::{
        AuditHmacKey, OrderIdempotencyOperation, OrderIdempotencyRecoveryContext,
        OrderIdempotencyWorkflow, SqliteAuditWriter,
    },
    auth::{ORDERS_LIVE_CANCEL, ScopeSet},
    backend::{FakeBackend, FakeFixtureStore},
    cpapi::{ClientPortalClient, ClientPortalLiveWriter},
    domain::{
        AccountMode, AuditEventId, CurrencyCode, ErrorCode, GatewayError, LocalUserId,
        PreviewOrderType,
    },
    mcp::live_orders::{McpLiveOrderContext, handle_live_cancel},
    orders::{
        IdempotencyKey, KillSwitch, PaperToLiveMigrationChecklist, create_order_preview,
        recover_pending_order_idempotency,
    },
};
use serde_json::json;
use std::sync::Arc;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn recovered_submit_charges_only_the_verified_approved_notional()
-> Result<(), Box<dyn std::error::Error>> {
    for (mismatch, legacy_stop) in [(false, false), (true, false), (false, true)] {
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let account = live::account_id();
        let mut order = live::validated_order(account.clone())?;
        if mismatch {
            order.quantity.value += rust_decimal::Decimal::ONE;
        }
        if legacy_stop {
            order.order_type = PreviewOrderType::Stop;
            order.stop_price = order.limit_price.clone();
        }
        let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
        audit
            .append_order_preview_for_mode(&preview, &order, AccountMode::Live)
            .await?;
        let approval = live::approval_for_order(account.clone(), &order);
        audit.append_approval(&approval).await?;
        let context = OrderIdempotencyRecoveryContext {
            workflow: OrderIdempotencyWorkflow::Live,
            operation: OrderIdempotencyOperation::Submit,
            account_id: account.clone(),
            broker_order_id: None,
        };
        let key = IdempotencyKey::new("lost-reply")?;
        audit
            .insert_order_pending_with_approvals(&key, "request", Some(&context), &[approval])
            .await?;
        let broker = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/recovery"));
        let report = recover_pending_order_idempotency(&audit, &broker).await?;
        assert_eq!(report.completed, 1);
        assert_eq!(
            audit.reserved_approvals(&key).await?[0].status,
            ibkr_agent_gateway::testing::approval::ApprovalStatus::Consumed
        );
        let currency = CurrencyCode::new("USD").ok_or("USD")?;
        let counts = audit
            .live_rate_counts_with_session_currency(&account, None, Some(&currency))
            .await;
        if mismatch || legacy_stop {
            assert_eq!(
                counts.err().map(|error| error.code),
                Some(ErrorCode::LiveLimitRefused)
            );
        } else {
            let counts = counts?;
            assert_eq!(counts.submitted_in_session, 1);
            assert_eq!(counts.session_notional, order.limit_price);
        }
    }
    Ok(())
}

async fn send_cancel(
    audit: &SqliteAuditWriter,
    uri: url::Url,
    key: &str,
) -> Result<serde_json::Value, GatewayError> {
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let registry = live::live_policy_registry()?;
    let operator = LocalUserId::from_static("operator");
    let writer = ClientPortalLiveWriter::new(ClientPortalClient::new(uri, false)?)
        .with_ticket_store(audit.clone());
    let ctx = McpLiveOrderContext {
        backend: &backend,
        audit_writer: audit,
        writer: &writer,
        policy_registry: &registry,
        live_config: live::live_config(live::account_id()),
        kill_switch: KillSwitch::open(operator.clone(), "test"),
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(operator),
    };
    handle_live_cancel(
        &ctx,
        &ScopeSet::local_with_live([ORDERS_LIVE_CANCEL])?,
        &json!({"account_id":"U1234567","broker_order_id":"999","idempotency_key":key}),
    )
    .await
}

#[tokio::test]
async fn ambiguous_submit_allows_independent_cancel_but_keeps_live_exposure_locked()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/U1234567/order/999"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"msg":"Request was submitted","order_id":999,"conid":265598}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Live,
        operation: OrderIdempotencyOperation::Submit,
        account_id: live::account_id(),
        broker_order_id: None,
    };
    let key = IdempotencyKey::new("ambiguous-submit")?;
    audit
        .insert_order_pending_with_context(&key, "request", Some(&context))
        .await?;
    audit
        .mark_order_failed_after_writer(
            &key,
            "request",
            &GatewayError::new(ErrorCode::BrokerResponseInvalid, "warning", false, None),
        )
        .await?;
    for _ in 0..2 {
        let receipt = send_cancel(&audit, server.uri().parse()?, "independent-cancel").await?;
        assert_eq!(receipt["status"], "pending_cancel");
        assert_eq!(receipt["simulation"], false);
    }
    let next = audit
        .insert_order_pending_with_context(&IdempotencyKey::new("next")?, "another", Some(&context))
        .await;
    assert_eq!(
        next.err().map(|e| e.code),
        Some(ErrorCode::LiveLimitRefused)
    );
    Ok(())
}

#[tokio::test]
async fn refused_connection_allows_same_key_retry_but_http_failure_does_not()
-> Result<(), Box<dyn std::error::Error>> {
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let key = "cancel-during-outage";
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/", listener.local_addr()?).parse()?;
    drop(listener);
    let refused = send_cancel(&audit, url, key).await;
    assert_eq!(
        refused.err().map(|e| e.code),
        Some(ErrorCode::BrokerRequestNotSent)
    );
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(400))
        .expect(1)
        .mount(&server)
        .await;
    for _ in 0..2 {
        let failure = send_cancel(&audit, server.uri().parse()?, key).await;
        assert_eq!(
            failure.err().map(|e| e.code),
            Some(ErrorCode::BrokerBackendUnavailable)
        );
    }
    Ok(())
}
