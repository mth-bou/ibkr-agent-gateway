//! Contract tests for [`ClientPortalPaperWriter`] against a mocked Client
//! Portal Gateway.

use ibkr_agent_gateway::testing::cpapi::{ClientPortalClient, ClientPortalPaperWriter};
use ibkr_agent_gateway::testing::domain::{
    AccountId, AssetClass, BrokerOrderId, ContractId, CurrencyCode, ErrorCode, GatewayError, Money,
    OrderIntentId, OrderPreviewId, OrderSide, PreviewOrderType, Quantity, TimeInForce,
    ValidatedOrder, ValidatedOrderId,
};
use ibkr_agent_gateway::testing::orders::{IdempotencyKey, OrderModifyFields, PaperOrderWriter};
use rust_decimal::Decimal;
use serde_json::json;
use time::{Duration, OffsetDateTime};
use url::Url;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn limit_order() -> Result<ValidatedOrder, GatewayError> {
    let Some(currency) = CurrencyCode::new("USD") else {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Static currency is invalid",
            false,
            None,
        ));
    };
    Ok(ValidatedOrder {
        validated_order_id: ValidatedOrderId::new(),
        preview_id: OrderPreviewId::new(),
        intent_id: OrderIntentId::new(),
        account_id: AccountId::from_static("DU1234567"),
        contract_id: ContractId::from_static("265598"),
        symbol: Some("AAPL".to_string()),
        asset_class: Some(AssetClass::Stock),
        side: OrderSide::Buy,
        quantity: Quantity::new(Decimal::new(10, 0)),
        order_type: PreviewOrderType::Limit,
        limit_price: Some(Money {
            amount: Decimal::new(12345, 2),
            currency,
        }),
        stop_price: None,
        trailing_amount: None,
        trailing_percent: None,
        time_in_force: TimeInForce::Day,
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(5),
        warnings: Vec::new(),
    })
}

fn client(server: &MockServer) -> Result<ClientPortalClient, Box<dyn std::error::Error>> {
    let base = Url::parse(&format!("{}/", server.uri()))?;
    Ok(ClientPortalClient::new(base, false)?)
}

#[tokio::test]
async fn paper_submit_returns_broker_order_id_on_happy_path()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .and(body_partial_json(json!({
            "orders": [{
                "acctId": "DU1234567",
                "cOID": "paper-idem-key-1",
                "conid": 265598,
                "orderType": "LMT",
                "side": "BUY",
                "tif": "DAY",
            }]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "order_id": "1234567890",
                "order_status": "Submitted"
            }
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let writer = ClientPortalPaperWriter::with_config(
        client(&server)?,
        ibkr_agent_gateway::testing::config::PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU1234567")],
        },
    );
    let order = limit_order()?;
    let key = IdempotencyKey::new("paper-idem-key-1")?;
    let receipt = writer.submit_paper(&order, &key).await?;
    assert_eq!(receipt.broker_order_id.as_str(), "1234567890");
    assert_eq!(receipt.broker_status.as_deref(), Some("Submitted"));
    Ok(())
}

#[tokio::test]
async fn paper_cancel_returns_receipt_for_pending_cancel() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/1234567890"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "msg": "Request was submitted",
            "order_id": "1234567890",
            "order_status": "PendingCancel"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let writer = ClientPortalPaperWriter::with_config(
        client(&server)?,
        ibkr_agent_gateway::testing::config::PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU1234567")],
        },
    );
    let key = IdempotencyKey::new("paper-cancel-key")?;
    let receipt = writer
        .cancel_paper(
            &AccountId::from_static("DU1234567"),
            &BrokerOrderId::from_static("1234567890"),
            &key,
        )
        .await?;
    assert_eq!(receipt.broker_order_id.as_str(), "1234567890");
    assert!(receipt.accepted);
    assert_eq!(receipt.broker_status.as_deref(), Some("PendingCancel"));
    Ok(())
}

#[tokio::test]
async fn paper_modify_posts_bounded_changes() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/order/1234567890"))
        .and(wiremock::matchers::body_json(json!({
                "acctId": "DU1234567",
                "cOID": "submit-before-modify",
                "conid": 265598, "orderType": "LMT", "side": "BUY", "quantity": 10, "tif": "DAY",
                "price": 124.50
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "msg": "Request was submitted",
            "order_id": "1234567890",
            "order_status": "PreSubmitted"
        }])))
        .expect(1)
        .mount(&server)
        .await;

    let Some(currency) = CurrencyCode::new("USD") else {
        return Err("USD should be valid".into());
    };
    let writer = ClientPortalPaperWriter::with_config(
        client(&server)?,
        ibkr_agent_gateway::testing::config::PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU1234567")],
        },
    );
    let audit = ibkr_agent_gateway::testing::audit::SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(ibkr_agent_gateway::testing::audit::AuditHmacKey::ephemeral()?),
    )
    .await?;
    let writer = writer.with_ticket_store(audit);
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"1234567890","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    writer
        .submit_paper(
            &limit_order()?,
            &IdempotencyKey::new("submit-before-modify")?,
        )
        .await?;
    let key = IdempotencyKey::new("paper-modify-key")?;
    let receipt = writer
        .modify_paper(
            &AccountId::from_static("DU1234567"),
            &BrokerOrderId::from_static("1234567890"),
            &OrderModifyFields {
                quantity: None,
                limit_price: Some(Money {
                    amount: Decimal::new(12450, 2),
                    currency,
                }),
                stop_price: None,
                time_in_force: None,
                trailing_amount: None,
                trailing_percent: None,
            },
            &key,
        )
        .await?;

    assert_eq!(receipt.broker_order_id.as_str(), "1234567890");
    assert!(receipt.accepted);
    assert_eq!(receipt.broker_status.as_deref(), Some("PreSubmitted"));
    Ok(())
}

#[tokio::test]
async fn paper_writer_refuses_live_or_ambiguous_account_ids_before_network()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let key = IdempotencyKey::new("paper-guard")?;
    for id in ["U1234567", "DU", "DU123/other", "DU12abc", "du1234567"] {
        let account = AccountId::new(id).ok_or("test account")?;
        let writer = ClientPortalPaperWriter::with_config(
            client(&server)?,
            ibkr_agent_gateway::testing::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![account.clone()],
            },
        );
        let mut order = limit_order()?;
        order.account_id = account.clone();
        let submit = writer
            .submit_paper(&order, &key)
            .await
            .err()
            .ok_or("live submit accepted")?;
        assert_eq!(submit.code, ErrorCode::PaperTradingDisabled);
        let cancel = writer
            .cancel_paper(&account, &BrokerOrderId::from_static("123"), &key)
            .await
            .err()
            .ok_or("live cancel accepted")?;
        assert_eq!(cancel.code, ErrorCode::PaperTradingDisabled);
        let modify = writer
            .modify_paper(
                &account,
                &BrokerOrderId::from_static("123"),
                &OrderModifyFields {
                    quantity: Some(Quantity::new(Decimal::ONE)),
                    limit_price: None,
                    stop_price: None,
                    time_in_force: None,
                    trailing_amount: None,
                    trailing_percent: None,
                },
                &key,
            )
            .await
            .err()
            .ok_or("live modify accepted")?;
        assert_eq!(modify.code, ErrorCode::PaperTradingDisabled);
    }
    assert!(
        server
            .received_requests()
            .await
            .ok_or("requests")?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn paper_writer_requires_deployment_authorization_even_for_du_accounts()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let writer = ClientPortalPaperWriter::new(client(&server)?);
    assert_eq!(
        writer
            .submit_paper(
                &limit_order()?,
                &IdempotencyKey::new("no-deployment-policy")?
            )
            .await
            .err()
            .ok_or("unconfigured writer accepted submit")?
            .code,
        ErrorCode::PaperTradingDisabled
    );
    assert!(
        server
            .received_requests()
            .await
            .ok_or("requests")?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn mcp_paper_runtime_honors_deployment_config_and_injected_broker_writer()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalService,
        audit::{AuditHmacKey, SqliteAuditWriter},
        auth::{ORDERS_PAPER_CANCEL, ORDERS_PAPER_MODIFY, ORDERS_PAPER_SUBMIT, ScopeSet},
        backend::{FakeBackend, FakeFixtureStore},
        config::PaperTradingConfig,
        domain::{AuditEventId, LocalUserId},
        mcp::order_workflows::{
            McpOrderWorkflowContext, McpPaperOrderRuntime, handle_paper_cancel_with_runtime,
            handle_paper_modify_with_runtime, handle_paper_submit_with_runtime,
        },
        orders::create_order_preview,
    };
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"1234567891","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/1234567891"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"1234567891","order_status":"PendingCancel"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/order/1234567891"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"1234567891","order_status":"PreSubmitted"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let config = PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![AccountId::from_static("DU1234567")],
    };
    let broker = ClientPortalPaperWriter::with_config(client(&server)?, config.clone());
    let audit = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let broker = broker.with_ticket_store(audit.clone());
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &audit,
    };
    let order = limit_order()?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    audit.append_order_preview(&preview, &order).await?;
    let approval = ApprovalService::default().create_approval(
        order.preview_id,
        order.account_id,
        LocalUserId::from_static("operator"),
        300,
    );
    audit.append_approval(&approval).await?;
    let args = json!({"account_id":"DU1234567","approval_id":approval.approval_id.as_uuid().to_string(),"idempotency_key":"mcp-injected-paper"});
    let scopes = ScopeSet::local_with_paper([
        ORDERS_PAPER_SUBMIT,
        ORDERS_PAPER_CANCEL,
        ORDERS_PAPER_MODIFY,
    ])?;
    let mut mismatched_args = args.clone();
    mismatched_args["account_id"] = json!("DU9999999");
    let both_accounts = PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![
            AccountId::from_static("DU1234567"),
            AccountId::from_static("DU9999999"),
        ],
    };
    let both_runtime = McpPaperOrderRuntime {
        config: &both_accounts,
        writer: &broker,
    };
    assert_eq!(
        handle_paper_submit_with_runtime(&context, &both_runtime, &scopes, &mismatched_args)
            .await
            .err()
            .ok_or("request account mismatch accepted")?
            .code,
        ErrorCode::PaperApprovalRequired
    );

    for denied_config in [
        PaperTradingConfig::default(),
        PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU9999999")],
        },
    ] {
        let denied = McpPaperOrderRuntime {
            config: &denied_config,
            writer: &broker,
        };
        assert_eq!(
            handle_paper_submit_with_runtime(&context, &denied, &scopes, &args)
                .await
                .err()
                .ok_or("deployment config bypassed")?
                .code,
            ErrorCode::PaperTradingDisabled
        );
    }
    assert!(
        server
            .received_requests()
            .await
            .ok_or("requests")?
            .is_empty()
    );
    let runtime = McpPaperOrderRuntime {
        config: &config,
        writer: &broker,
    };
    let first = handle_paper_submit_with_runtime(&context, &runtime, &scopes, &args).await?;
    assert_eq!(first["broker_order_id"], "1234567891");
    assert_eq!(
        handle_paper_submit_with_runtime(&context, &runtime, &scopes, &args).await?,
        first
    );
    handle_paper_modify_with_runtime(&context,&runtime,&scopes,&json!({"account_id":"DU1234567","broker_order_id":"1234567891","quantity":"3","idempotency_key":"mcp-injected-modify"})).await?;
    handle_paper_cancel_with_runtime(&context,&runtime,&scopes,&json!({"account_id":"DU1234567","broker_order_id":"1234567891","idempotency_key":"mcp-injected-cancel"})).await?;
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn unknown_paper_ticket_refuses_modification_before_network()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let writer = ClientPortalPaperWriter::with_config(
        client(&server)?,
        ibkr_agent_gateway::testing::config::PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU1234567")],
        },
    );
    let error = writer
        .modify_paper(
            &AccountId::from_static("DU1234567"),
            &BrokerOrderId::from_static("999999"),
            &OrderModifyFields {
                quantity: Some(Quantity::new(Decimal::ONE)),
                limit_price: None,
                stop_price: None,
                time_in_force: None,
                trailing_amount: None,
                trailing_percent: None,
            },
            &IdempotencyKey::new("unknown-ticket")?,
        )
        .await
        .err()
        .ok_or("unknown ticket modified")?;
    assert_eq!(error.code, ErrorCode::OrderValidationFailed);
    assert!(
        server
            .received_requests()
            .await
            .ok_or("requests")?
            .is_empty()
    );
    Ok(())
}

fn paper_config() -> ibkr_agent_gateway::testing::config::PaperTradingConfig {
    ibkr_agent_gateway::testing::config::PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![AccountId::from_static("DU1234567")],
    }
}

fn quantity_change() -> OrderModifyFields {
    OrderModifyFields {
        quantity: Some(Quantity::new(Decimal::new(5, 0))),
        limit_price: None,
        stop_price: None,
        time_in_force: None,
        trailing_amount: None,
        trailing_percent: None,
    }
}

async fn recorded_writer(
    server: &MockServer,
) -> Result<
    (
        ClientPortalPaperWriter,
        ibkr_agent_gateway::testing::audit::SqliteAuditWriter,
    ),
    Box<dyn std::error::Error>,
> {
    let audit = ibkr_agent_gateway::testing::audit::SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(ibkr_agent_gateway::testing::audit::AuditHmacKey::ephemeral()?),
    )
    .await?;
    let writer = ClientPortalPaperWriter::with_config(client(server)?, paper_config())
        .with_ticket_store(audit.clone());
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"1234567892", "order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(server)
        .await;
    writer
        .submit_paper(&limit_order()?, &IdempotencyKey::new("original-client-id")?)
        .await?;
    Ok((writer, audit))
}

#[tokio::test]
async fn uncertain_modifications_remain_blocked_across_writer_reconstruction()
-> Result<(), Box<dyn std::error::Error>> {
    for response in [
        json!([{"order_id":"foreign", "order_status":"Submitted"}]),
        json!([{"id":"warning-id", "message":["confirm"]}]),
        json!([{"order_id":"1234567892", "order_status":"PendingModify"}]),
        json!([{"order_id":"1234567892", "order_status":"Rejected"}]),
        json!([{"order_id":"1234567892", "order_status":"Submitted", "error":"refused"}]),
        json!([{"order_id":"1234567892"}]),
        json!([]),
        json!([{}, {}]),
    ] {
        let server = MockServer::start().await;
        let (writer, audit) = recorded_writer(&server).await?;
        Mock::given(method("POST"))
            .and(path("/iserver/account/DU1234567/order/1234567892"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .expect(1)
            .mount(&server)
            .await;
        let _outcome = writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("first-change")?,
            )
            .await;
        let reconstructed = ClientPortalPaperWriter::with_config(client(&server)?, paper_config())
            .with_ticket_store(audit);
        let error = reconstructed
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("second-change")?,
            )
            .await
            .err()
            .ok_or("uncertain ticket reused")?;
        assert_eq!(error.code, ErrorCode::OrderValidationFailed);
        assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 2);
    }
    Ok(())
}

#[tokio::test]
async fn invalid_changes_restore_original_ticket_and_preserve_currency_and_shape()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let (writer, _) = recorded_writer(&server).await?;
    let mut zero = quantity_change();
    zero.quantity = Some(Quantity::new(Decimal::ZERO));
    let mut foreign_currency = quantity_change();
    foreign_currency.limit_price = Some(Money {
        amount: Decimal::ONE,
        currency: CurrencyCode::new("EUR").ok_or("currency")?,
    });
    let mut negative = quantity_change();
    negative.limit_price = Some(Money {
        amount: -Decimal::ONE,
        currency: CurrencyCode::new("USD").ok_or("currency")?,
    });
    let mut invalid_type = quantity_change();
    invalid_type.stop_price = Some(Money {
        amount: Decimal::ONE,
        currency: CurrencyCode::new("USD").ok_or("currency")?,
    });
    let mut empty = quantity_change();
    empty.quantity = None;
    for changes in [zero, foreign_currency, negative, invalid_type, empty] {
        let error = writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &changes,
                &IdempotencyKey::new("invalid-change")?,
            )
            .await
            .err()
            .ok_or("invalid change accepted")?;
        assert_eq!(error.code, ErrorCode::OrderValidationFailed);
    }
    Mock::given(method("POST")).and(path("/iserver/account/DU1234567/order/1234567892"))
        .and(wiremock::matchers::body_json(json!({"acctId":"DU1234567", "cOID":"original-client-id", "conid":265598, "orderType":"LMT", "side":"BUY", "quantity":5, "price":123.45, "tif":"DAY"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"order_id":"1234567892","order_status":"Submitted"}]))).expect(1).mount(&server).await;
    assert!(
        writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("valid-change")?
            )
            .await?
            .accepted
    );
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn stored_tickets_are_bound_to_gateway_and_account() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    let (_, audit) = recorded_writer(&server).await?;
    let other = MockServer::start().await;
    let writer = ClientPortalPaperWriter::with_config(client(&other)?, paper_config())
        .with_ticket_store(audit);
    assert!(
        writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("foreign-gateway")?
            )
            .await
            .is_err()
    );
    assert!(
        other
            .received_requests()
            .await
            .ok_or("requests")?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn cancellation_invalidates_ticket_even_if_broker_response_is_uncertain()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let (writer, _) = recorded_writer(&server).await?;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/1234567892"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        writer
            .cancel_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &IdempotencyKey::new("cancel")?
            )
            .await
            .is_err()
    );
    assert!(
        writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("after-cancel")?
            )
            .await
            .is_err()
    );
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn concurrent_modify_and_cancel_cannot_restore_a_stale_ticket()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let (writer, audit) = recorded_writer(&server).await?;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/order/1234567892"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_millis(200))
                .set_body_json(json!([{"order_id":"1234567892", "order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/1234567892"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"1234567892", "order_status":"PendingCancel"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let first_writer = writer.clone();
    let first = tokio::spawn(async move {
        first_writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("concurrent-first")?,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if server
                .received_requests()
                .await
                .is_some_and(|requests| requests.len() >= 2)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await?;
    let second_writer = ClientPortalPaperWriter::with_config(client(&server)?, paper_config())
        .with_ticket_store(audit);
    assert!(
        second_writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("concurrent-second")?
            )
            .await
            .is_err()
    );
    assert!(
        writer
            .cancel_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &IdempotencyKey::new("concurrent-cancel")?
            )
            .await?
            .accepted
    );
    // The broker confirmed the earlier modification. Recording that fact must
    // neither strand a writer reservation nor permit another modification.
    assert!(first.await??.accepted);
    assert!(
        second_writer
            .modify_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("1234567892"),
                &quantity_change(),
                &IdempotencyKey::new("after-race")?
            )
            .await
            .is_err()
    );
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn stopped_and_trailing_modifications_preserve_original_fields()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::audit::{AuditHmacKey, SqliteAuditWriter};
    for kind in [
        PreviewOrderType::Stop,
        PreviewOrderType::StopLimit,
        PreviewOrderType::TrailingStop,
    ] {
        let server = MockServer::start().await;
        let audit = SqliteAuditWriter::connect(
            "sqlite::memory:",
            std::sync::Arc::new(AuditHmacKey::ephemeral()?),
        )
        .await?;
        let writer = ClientPortalPaperWriter::with_config(client(&server)?, paper_config())
            .with_ticket_store(audit);
        let mut order = limit_order()?;
        order.order_type = kind;
        order.stop_price = Some(Money {
            amount: Decimal::new(120, 0),
            currency: CurrencyCode::new("USD").ok_or("currency")?,
        });
        let mut changes = quantity_change();
        let mut expected = json!({"acctId":"DU1234567", "cOID":"original-stop", "conid":265598, "side":"BUY", "quantity":5,"tif":"GTC"});
        changes.time_in_force = Some(TimeInForce::GoodTillCancelled);
        match kind {
            PreviewOrderType::Stop => {
                order.limit_price = None;
                changes.stop_price = order.stop_price.clone();
                expected["orderType"] = json!("STP");
                expected["price"] = json!(120);
            }
            PreviewOrderType::StopLimit => {
                changes.limit_price = order.limit_price.clone();
                changes.stop_price = order.stop_price.clone();
                expected["orderType"] = json!("STP LMT");
                expected["auxPrice"] = json!(120);
                expected["price"] = json!(123.45);
            }
            PreviewOrderType::TrailingStop => {
                order.limit_price = None;
                order.stop_price = None;
                order.trailing_amount = Some(Money {
                    amount: Decimal::ONE,
                    currency: CurrencyCode::new("USD").ok_or("currency")?,
                });
                changes.trailing_percent = Some(Decimal::new(2, 0));
                expected["orderType"] = json!("TRAIL");
                expected["trailingType"] = json!("%");
                expected["trailingAmt"] = json!(2);
            }
            _ => return Err("unexpected order type".into()),
        }
        let mut original = expected.clone();
        original["quantity"] = json!(10);
        original["tif"] = json!("DAY");
        if kind == PreviewOrderType::TrailingStop {
            original["trailingType"] = json!("amt");
            original["trailingAmt"] = json!(1);
        }
        Mock::given(method("POST"))
            .and(path("/iserver/account/DU1234567/orders"))
            .and(wiremock::matchers::body_json(json!({"orders":[original]})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"order_id":"1234567892", "order_status":"Submitted"}])),
            )
            .expect(1)
            .mount(&server)
            .await;
        writer
            .submit_paper(&order, &IdempotencyKey::new("original-stop")?)
            .await?;
        Mock::given(method("POST"))
            .and(path("/iserver/account/DU1234567/order/1234567892"))
            .and(wiremock::matchers::body_json(expected))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"order_id":"1234567892", "order_status":"Submitted"}])),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            writer
                .modify_paper(
                    &order.account_id,
                    &BrokerOrderId::from_static("1234567892"),
                    &changes,
                    &IdempotencyKey::new("stop-change")?
                )
                .await?
                .accepted
        );
    }
    Ok(())
}

#[tokio::test]
async fn ticket_storage_failure_after_broker_acceptance_keeps_submission_reserved()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalService,
        audit::{AuditHmacKey, SqliteAuditWriter},
        auth::{ORDERS_PAPER_SUBMIT, ScopeSet},
        backend::{FakeBackend, FakeFixtureStore},
        domain::{AuditEventId, LocalUserId},
        mcp::order_workflows::{
            McpOrderWorkflowContext, McpPaperOrderRuntime, handle_paper_submit_with_runtime,
        },
        orders::create_order_preview,
    };
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"8123456","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    let database =
        std::env::temp_dir().join(format!("ibkr-ticket-failure-{}.db", uuid::Uuid::new_v4()));
    let url = format!("sqlite://{}?mode=rwc", database.display());
    let audit =
        SqliteAuditWriter::connect(&url, std::sync::Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let order = limit_order()?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    audit.append_order_preview(&preview, &order).await?;
    let approval = ApprovalService::default().create_approval(
        order.preview_id,
        order.account_id,
        LocalUserId::from_static("operator"),
        300,
    );
    audit.append_approval(&approval).await?;
    let pool = sqlx_sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    sqlx_core::query::query("DROP TABLE broker_order_tickets")
        .execute(&pool)
        .await?;
    let broker = ClientPortalPaperWriter::with_config(client(&server)?, paper_config())
        .with_ticket_store(audit.clone());
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &audit,
    };
    let config = paper_config();
    let runtime = McpPaperOrderRuntime {
        config: &config,
        writer: &broker,
    };
    let scopes = ScopeSet::local_with_paper([ORDERS_PAPER_SUBMIT])?;
    let args = json!({"account_id":"DU1234567","approval_id":approval.approval_id.as_uuid().to_string(),"idempotency_key":"accepted-but-not-stored"});
    let error = handle_paper_submit_with_runtime(&context, &runtime, &scopes, &args)
        .await
        .err()
        .ok_or("storage failure hidden")?;
    assert_eq!(error.code, ErrorCode::BrokerResponseInvalid);
    assert_eq!(audit.pending_order_idempotency_records().await?.len(), 1);
    assert_eq!(
        audit
            .reserved_approvals(&IdempotencyKey::new("accepted-but-not-stored")?)
            .await?
            .len(),
        1
    );
    assert!(
        handle_paper_submit_with_runtime(&context, &runtime, &scopes, &args)
            .await
            .is_err()
    );
    pool.close().await;
    drop(broker);
    drop(audit);
    let _ = std::fs::remove_file(database);
    Ok(())
}

#[tokio::test]
async fn late_submit_after_cancel_does_not_make_a_ticket_modifiable()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::audit::{AuditHmacKey, SqliteAuditWriter};
    let server = MockServer::start().await;
    let db = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let writer = ClientPortalPaperWriter::with_config(client(&server)?, paper_config())
        .with_ticket_store(db);
    let order = limit_order()?;
    let id = BrokerOrderId::from_static("1234567892");
    Mock::given(method("DELETE"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"1234567892","order_status":"PendingCancel"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"1234567892","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    writer
        .cancel_paper(
            &order.account_id,
            &id,
            &IdempotencyKey::new("early-cancel")?,
        )
        .await?;
    writer
        .submit_paper(&order, &IdempotencyKey::new("late-reply")?)
        .await?;
    assert!(
        writer
            .modify_paper(
                &order.account_id,
                &id,
                &quantity_change(),
                &IdempotencyKey::new("after-late-reply")?
            )
            .await
            .is_err()
    );
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 2);
    Ok(())
}
