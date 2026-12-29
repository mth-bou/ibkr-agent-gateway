use super::*;
use crate::internal::{
    audit::AuditHmacKey,
    auth::{ORDERS_PREVIEW, ScopeSet},
    backend::{ClientPortalBackend, FakeBackend, FakeFixtureStore},
    cpapi::ClientPortalClient,
    domain::{AuditEventId, ValidatedOrder},
    mcp::order_workflows::{McpOrderWorkflowContext, handle_order_preview},
};
use std::sync::Arc;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn demo() -> FakeBackend {
    FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"))
}

async fn db() -> Test<SqliteAuditWriter> {
    Ok(SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?)
}

async fn preview(audit: &SqliteAuditWriter) -> Test<ValidatedOrder> {
    preview_for(audit, &demo(), "DU1234567").await
}

async fn preview_for(
    audit: &SqliteAuditWriter,
    backend: &dyn IbkrBackend,
    account: &str,
) -> Test<ValidatedOrder> {
    let preview = handle_order_preview(
        &McpOrderWorkflowContext {
            backend,
            audit_writer: audit,
        },
        &ScopeSet::local_with_paper([ORDERS_PREVIEW])?,
        &json!({
            "account_id":account,"symbol":"AAPL","side":"buy","quantity":"2",
            "order_type":"limit","limit_price":"100","time_in_force":"day"
        }),
    )
    .await?;
    let id = OrderPreviewId::parse(preview["preview_id"].as_str().ok_or("preview")?)?;
    Ok(audit
        .load_order_preview(&id)
        .await?
        .ok_or("missing preview")?
        .validated_order)
}

async fn portal() -> Test<(MockServer, ClientPortalBackend)> {
    let server = MockServer::start().await;
    let client =
        ClientPortalClient::new(url::Url::parse(&format!("{}/v1/api/", server.uri()))?, true)?;
    Ok((
        server,
        ClientPortalBackend::new(client, Arc::new(AuditHmacKey::ephemeral()?)),
    ))
}

async fn mock_read(server: &MockServer, route: &str, response: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/v1/api/iserver/{route}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .mount(server)
        .await;
}

#[tokio::test]
async fn demo_has_no_synthetic_fees_or_margin_and_binds_the_preview_to_its_owner() -> Test {
    let audit = db().await?;
    let mut order = preview(&audit).await?;
    let id = order.preview_id.as_uuid().to_string();
    let result = impact(&demo(), &audit, &order.account_id, &id).await?;
    assert_eq!(result["local_estimated_cost"]["amount"], "200");
    assert_eq!(result["account_mode"], "paper");
    assert_eq!(result["simulation"], true);
    assert_eq!(result["broker_submitted"], false);
    assert!(result["broker_estimate"].is_null());
    let wrong = AccountId::from_static("DU9999999");
    let missing = OrderPreviewId::new().as_uuid().to_string();
    order.preview_id = OrderPreviewId::new();
    order.expires_at = OffsetDateTime::now_utc() - time::Duration::minutes(1);
    let expired =
        crate::internal::orders::create_order_preview(&order, AuditEventId::new(), None, None)?;
    audit.append_order_preview(&expired, &order).await?;
    let old = order.preview_id.as_uuid().to_string();
    for (account, key) in [
        (&wrong, &id),
        (&order.account_id, &missing),
        (&order.account_id, &old),
    ] {
        let err = impact(&demo(), &audit, account, key)
            .await
            .err()
            .ok_or("accepted invalid preview")?;
        assert_eq!(err.code, ErrorCode::OrderValidationFailed);
        assert!(!err.message.contains("DU"));
    }
    Ok(())
}

#[tokio::test]
async fn trailing_impact_keeps_the_bound_currency_without_inventing_a_cost() -> Test {
    let audit = db().await?;
    let account = AccountId::from_static("DU1234567");
    let preview = handle_order_preview(
        &McpOrderWorkflowContext {
            backend: &demo(),
            audit_writer: &audit,
        },
        &ScopeSet::local_with_paper([ORDERS_PREVIEW])?,
        &json!({"account_id":account,"symbol":"AAPL","side":"sell","quantity":"2",
            "order_type":"trailing_stop","trailing_percent":"2.5","time_in_force":"gtc"}),
    )
    .await?;
    let id = preview["preview_id"].as_str().ok_or("preview")?;
    let stored = audit
        .load_order_preview(&OrderPreviewId::parse(id)?)
        .await?
        .ok_or("stored")?;
    assert_eq!(json!(stored.contract_currency), "USD");
    let report = impact(&demo(), &audit, &account, id).await?;
    assert_eq!(report.get("local_estimated_cost"), Some(&Value::Null));
    assert_eq!(report["broker_submitted"], false);
    Ok(())
}

#[tokio::test]
async fn impact_refuses_changed_or_ambiguous_modes_before_quotes_and_estimates() -> Test {
    let audit = db().await?;
    let order = preview(&audit).await?;
    let id = order.preview_id.as_uuid().to_string();
    let paper = json!({"accountId":order.account_id,"account_mode":"paper"});
    let live = json!({"accountId":order.account_id,"account_mode":"live"});
    for (accounts, expected) in [
        (json!([live]), ErrorCode::ApprovalPreviewMismatch),
        (json!([paper, paper]), ErrorCode::OrderPolicyRefused),
        (json!([paper, live]), ErrorCode::OrderPolicyRefused),
        (json!([]), ErrorCode::OrderPolicyRefused),
    ] {
        let (server, backend) = portal().await?;
        Mock::given(method("GET"))
            .and(path("/v1/api/portfolio/accounts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(accounts))
            .expect(1)
            .mount(&server)
            .await;
        let error = impact(&backend, &audit, &order.account_id, &id)
            .await
            .err()
            .ok_or("unverified account accepted")?;
        assert_eq!(error.code, expected);
        assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn relay_account_visibility_is_not_a_direct_estimation_capability() -> Test {
    use crate::internal::sidecar::network::backend::RelayBackend;
    let audit = db().await?;
    let order = preview(&audit).await?;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/broker"))
        .and(wiremock::matchers::body_json(
            json!({"operation":"list_accounts"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"Ok":demo().list_accounts().await?})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let backend = RelayBackend::new(
        server.uri().parse()?,
        "synthetic-relay-gateway-credential-only",
    )?;
    let id = order.preview_id.as_uuid().to_string();
    let denied = impact(&backend, &audit, &order.account_id, &id).await;
    assert_eq!(
        denied.err().map(|error| error.code),
        Some(ErrorCode::BrokerCapabilityUnavailable)
    );
    Ok(())
}

#[test]
fn broker_estimates_require_valid_timestamps_before_preview_expiration() -> Test {
    let quote = OffsetDateTime::UNIX_EPOCH;
    let expires = quote + time::Duration::MINUTE;
    let (received, quoted) = estimate_times(expires - time::Duration::SECOND, quote, expires)?;
    assert_eq!(received, "1970-01-01T00:00:59Z");
    assert_eq!(quoted, "1970-01-01T00:00:00Z");
    for (receipt, source) in [
        (expires, quote),
        (expires + time::Duration::SECOND, quote),
        (quote, quote.replace_year(-1)?),
    ] {
        let denied = estimate_times(receipt, source, expires);
        assert_eq!(
            denied.err().map(|error| error.code),
            Some(ErrorCode::OrderValidationFailed)
        );
    }
    Ok(())
}

#[tokio::test]
async fn impact_refuses_currency_changes_before_contacting_the_estimation_endpoint() -> Test {
    let audit = db().await?;
    let (server, backend) = portal().await?;
    let order = preview(&audit).await?;
    let account = &order.account_id;
    Mock::given(method("GET"))
        .and(path("/v1/api/portfolio/accounts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"accountId":account,"account_mode":"paper"}])),
        )
        .mount(&server)
        .await;
    mock_read(&server, "accounts", json!({"selectedAccount":account})).await;
    mock_read(
        &server,
        "contract/265598/info",
        json!({"con_id":265598,"currency":"EUR"}),
    )
    .await;
    mock_read(
        &server,
        "marketdata/snapshot",
        json!([{"conid":265598,"31":"100","6509":"RpB","_updated":1712596911593i64}]),
    )
    .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400))
        .expect(0)
        .mount(&server)
        .await;
    let id = order.preview_id.as_uuid().to_string();
    let denied = impact(&backend, &audit, account, &id).await;
    assert_eq!(
        denied.err().map(|error| error.code),
        Some(ErrorCode::OrderValidationFailed)
    );
    Ok(())
}

#[tokio::test]
async fn only_the_nonexecuting_broker_endpoint_is_used_after_snapshot_preflight() -> Test {
    check_estimate("DU1234567", "paper").await?;
    check_estimate("U1234567", "live").await
}

async fn check_estimate(account: &str, mode: &str) -> Test {
    let audit = db().await?;
    let (server, backend) = portal().await?;
    Mock::given(method("GET"))
        .and(path("/v1/api/portfolio/accounts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"accountId":account,"account_mode":mode}])),
        )
        .expect(3)
        .mount(&server)
        .await;
    mock_read(&server, "accounts", json!({"selectedAccount":account})).await;
    mock_read(
        &server,
        "secdef/search",
        json!([{"conid":"265598","symbol":"AAPL","secType":"STK"}]),
    )
    .await;
    mock_read(
        &server,
        "contract/265598/info",
        json!({"con_id":265598,"currency":"USD"}),
    )
    .await;
    let order = preview_for(&audit, &backend, account).await?;
    let id = order.preview_id.as_uuid().to_string();
    let post = format!("/v1/api/iserver/account/{account}/orders/whatif");
    Mock::given(method("POST"))
        .and(path(post.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "amount":{"commission":"1 USD"},"initial":{"change":"20"},"warn":"private"
        })))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        impact(&backend, &audit, &order.account_id, &id)
            .await
            .is_err()
    );
    Mock::given(method("GET"))
        .and(path("/v1/api/iserver/marketdata/snapshot"))
        .and(query_param("conids", "265598"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!([{"conid":265598,"31":"100","6509":"RpB","_updated":1712596911593i64}]),
        ))
        .mount(&server)
        .await;
    let result = impact(&backend, &audit, &order.account_id, &id).await?;
    assert_eq!(result["account_mode"], mode);
    assert_eq!(result["simulation"], false);
    assert_eq!(result["broker_submitted"], false);
    assert_eq!(
        result["broker_estimate"]["estimated_commission"]["amount"],
        "1"
    );
    assert_eq!(result["market_data_status"], "live");
    assert!(result["quote_at"].is_string());
    assert!(!result.to_string().contains("private"));
    let requests = server.received_requests().await.ok_or("no requests")?;
    let (last, preflight) = requests.split_last().ok_or("no preflight")?;
    assert!(preflight.iter().all(|r| r.method.as_str() == "GET"));
    assert_eq!(last.url.path(), post);
    assert_eq!(
        last.body_json::<Value>()?,
        json!({"orders":[{
            "acctId":account, "conid":265598, "side":"BUY", "orderType":"LMT",
            "quantity":2, "price":100, "tif":"DAY"
        }]})
    );
    Ok(())
}

use crate::internal::{
    audit::{OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow},
    domain::BrokerOrderId,
    orders::IdempotencyKey,
};

async fn reserve(
    audit: &SqliteAuditWriter,
    operation: OrderIdempotencyOperation,
) -> Test<(AccountId, IdempotencyKey)> {
    let key = IdempotencyKey::new("private-request")?;
    let account = AccountId::from_static("DU1234567");
    let context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Paper,
        operation,
        account_id: account.clone(),
        broker_order_id: (operation != OrderIdempotencyOperation::Submit)
            .then(|| BrokerOrderId::from_static("123")),
    };
    audit
        .insert_order_pending_with_context(&key, "hash", Some(&context))
        .await?;
    Ok((account, key))
}

#[tokio::test]
async fn reconciliation_never_queries_the_broker_for_a_simulated_receipt() -> Test {
    let (server, backend) = portal().await?;
    for operation in [
        OrderIdempotencyOperation::Submit,
        OrderIdempotencyOperation::Modify,
        OrderIdempotencyOperation::Cancel,
    ] {
        let audit = db().await?;
        let (account, key) = reserve(&audit, operation).await?;
        audit.insert_order_idempotency(
            &key,
            "hash",
            &json!({
                "account_id":account,"status":"submitted","broker_order_id":"123","simulation":true
            }),
        ).await?;
        let report = reconcile(&backend, &audit, &account, key.as_str()).await?;
        assert_eq!(report["local"]["simulation"], true);
        assert_eq!(report["orders_read"], "not_requested");
        assert_eq!(report["outcome"], "unknown");
        assert!(report["broker_status"].is_null());
        assert_eq!(report["retry_safe"], false);
    }
    assert!(server.received_requests().await.ok_or("no log")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn reconciliation_keeps_operator_resolution_without_contacting_the_broker() -> Test {
    let (server, backend) = portal().await?;
    let audit = db().await?;
    let (account, key) = reserve(&audit, OrderIdempotencyOperation::Submit).await?;
    sqlx_core::query::query(
        "UPDATE order_idempotency_records SET workflow_kind = 'live', status = 'resolved_not_applied'
         WHERE idempotency_key = ?1",
    )
    .bind(key.as_str())
    .execute(audit.test_pool())
    .await?;
    let report = reconcile(&backend, &audit, &account, key.as_str()).await?;
    assert_eq!(report["local"]["writer_state"], "resolved_not_applied");
    assert!(report["local"]["receipt_status"].is_null());
    assert!(report["broker_status"].is_null());
    assert_eq!(report["retry_safe"], false);
    assert!(server.received_requests().await.ok_or("no log")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn read_only_reconciliation_is_account_scoped_and_leaves_reservations_untouched() -> Test {
    let audit = db().await?;
    let (account, key) = reserve(&audit, OrderIdempotencyOperation::Submit).await?;
    let (server, backend) = portal().await?;
    let other = AccountId::from_static("DU9999999");
    let unknown = reconcile(&backend, &audit, &other, "unknown").await?;
    assert_eq!(
        unknown,
        reconcile(&backend, &audit, &other, key.as_str()).await?
    );
    assert_eq!(unknown["outcome"], "unknown");
    assert_eq!(unknown["orders_read"], "not_requested");
    assert!(server.received_requests().await.ok_or("no log")?.is_empty());
    let simulated = reconcile(&demo(), &audit, &account, key.as_str()).await?;
    assert_eq!(simulated["local"]["writer_state"], "pending_writer");
    assert!(simulated["local"]["simulation"].is_null());
    assert_eq!(simulated["outcome"], "unknown");
    mock_read(&server, "accounts", json!({"selectedAccount":"DU1234567"})).await;
    mock_read(
        &server,
        "account/orders",
        json!({"snapshot":true,"orders":[
            {"acct":"DU1234567","orderId":123,"order_ref":key.as_str(),"status":"Submitted"},
            {"acct":"DU9999999","orderId":321,"order_ref":key.as_str(),"status":"Cancelled"}
        ]}),
    )
    .await;
    mock_read(
        &server,
        "contract/265598/info",
        json!({"con_id":265598,"currency":"USD"}),
    )
    .await;
    let incomplete = reconcile(&backend, &audit, &account, key.as_str()).await?;
    assert_eq!(incomplete["outcome"], "broker_observed");
    assert_eq!(incomplete["orders_read"], "matched");
    assert_eq!(incomplete["executions_read"], "failed");
    assert!(incomplete["matched_executions"].is_null());
    assert_eq!(incomplete["retry_safe"], false);
    let trade = json!({"account":"DU1234567","execution_id":"private-execution","conid":265598,"order_ref":key.as_str(),"size":2,"price":"100","trade_time_r":1702317649000i64});
    mock_read(&server,"account/trades",json!([trade,trade,{"account":"DU9999999","order_ref":key.as_str(),"execution_id":"other"}])).await;
    let report = reconcile(&backend, &audit, &account, key.as_str()).await?;
    assert_eq!(report["outcome"], "broker_observed");
    assert_eq!(report["broker_status"], "open");
    assert_eq!(report["executions_read"], "completed");
    assert_eq!(report["matched_executions"], 1);
    assert_eq!(report["retry_safe"], false);
    assert!(!report.to_string().contains("private"));
    assert_eq!(audit.pending_order_idempotency_records().await?.len(), 1);
    assert!(
        server
            .received_requests()
            .await
            .ok_or("no log")?
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    Ok(())
}

#[tokio::test]
async fn missing_ambiguous_failed_and_inconsistent_submits_remain_unknown() -> Test {
    let audit = db().await?;
    let (account, key) = reserve(&audit, OrderIdempotencyOperation::Submit).await?;
    let (server, backend) = portal().await?;
    let unavailable = reconcile(&backend, &audit, &account, key.as_str()).await?;
    assert_eq!(unavailable["outcome"], "unknown");
    assert_eq!(unavailable["orders_read"], "failed");
    assert_eq!(unavailable["executions_read"], "not_requested");
    assert_eq!(unavailable["retry_safe"], false);
    mock_read(&server, "accounts", json!({"selectedAccount":"DU1234567"})).await;
    let row = json!({"acct":"DU1234567","orderId":123,"order_ref":key.as_str(),"status":"Filled"});
    mock_read(
        &server,
        "account/orders",
        json!({"snapshot":true,"orders":[row,row]}),
    )
    .await;
    let error = GatewayError::new(
        ErrorCode::BrokerBackendUnavailable,
        "private failure",
        false,
        None,
    );
    audit
        .mark_order_failed_after_writer(&key, "hash", &error)
        .await?;
    let failed = reconcile(&backend, &audit, &account, key.as_str()).await?;
    assert_eq!(failed["local"]["writer_state"], "failed_after_writer");
    assert_eq!(failed["orders_read"], "ambiguous");
    assert!(failed["broker_status"].is_null());
    assert!(!failed.to_string().contains("private"));
    audit
        .insert_order_idempotency(
            &key,
            "hash",
            &json!({
                "account_id":account,"status":"submitted","broker_order_id":"456","simulation":false
            }),
        )
        .await?;
    let receipt = reconcile(&backend, &audit, &account, key.as_str()).await?;
    assert_eq!(receipt["local"]["receipt_status"], "submitted");
    assert_eq!(receipt["local"]["simulation"], false);
    assert_eq!(receipt["orders_read"], "no_match");
    assert!(receipt["broker_status"].is_null());
    assert_eq!(receipt["outcome"], "unknown");
    Ok(())
}

#[tokio::test]
async fn observed_cancellations_do_not_prove_a_specific_modify_or_cancel_request_succeeded() -> Test
{
    let (server, backend) = portal().await?;
    mock_read(&server, "accounts", json!({"selectedAccount":"DU1234567"})).await;
    mock_read(
        &server,
        "account/orders",
        json!({"snapshot":true,"orders":[{"acct":"DU1234567","orderId":123,"status":"Cancelled"}]}),
    )
    .await;
    for operation in [
        OrderIdempotencyOperation::Cancel,
        OrderIdempotencyOperation::Modify,
    ] {
        let audit = db().await?;
        let (account, key) = reserve(&audit, operation).await?;
        let report = reconcile(&backend, &audit, &account, key.as_str()).await?;
        assert_eq!(report["outcome"], "unknown");
        assert_eq!(report["broker_status"], "cancelled");
        assert_eq!(report["executions_read"], "not_requested");
        assert!(report["matched_executions"].is_null());
    }
    Ok(())
}
