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
                "order_id": "paper-1234567890",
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
    assert_eq!(receipt.broker_order_id.as_str(), "paper-1234567890");
    assert_eq!(receipt.broker_status.as_deref(), Some("Submitted"));
    Ok(())
}

#[tokio::test]
async fn paper_cancel_returns_receipt_for_pending_cancel() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/paper-1234567890"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "msg": "Request was submitted",
            "order_id": "paper-1234567890",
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
            &BrokerOrderId::from_static("paper-1234567890"),
            &key,
        )
        .await?;
    assert_eq!(receipt.broker_order_id.as_str(), "paper-1234567890");
    assert!(receipt.accepted);
    assert_eq!(receipt.broker_status.as_deref(), Some("PendingCancel"));
    Ok(())
}

#[tokio::test]
async fn paper_modify_posts_bounded_changes() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/order/paper-1234567890"))
        .and(body_partial_json(json!({
            "orders": [{
                "acctId": "DU1234567",
                "cOID": "paper-modify-key",
                "price": 124.50
            }]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "msg": "Request was submitted",
            "order_id": "paper-1234567890",
            "order_status": "PreSubmitted"
        })))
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
    let key = IdempotencyKey::new("paper-modify-key")?;
    let receipt = writer
        .modify_paper(
            &AccountId::from_static("DU1234567"),
            &BrokerOrderId::from_static("paper-1234567890"),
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

    assert_eq!(receipt.broker_order_id.as_str(), "paper-1234567890");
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
                .set_body_json(json!([{"order_id":"mcp-paper-real","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/mcp-paper-real"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"mcp-paper-real","order_status":"PendingCancel"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/order/mcp-paper-real"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"mcp-paper-real","order_status":"PreSubmitted"})),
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
    assert_eq!(first["broker_order_id"], "mcp-paper-real");
    assert_eq!(
        handle_paper_submit_with_runtime(&context, &runtime, &scopes, &args).await?,
        first
    );
    handle_paper_cancel_with_runtime(&context,&runtime,&scopes,&json!({"account_id":"DU1234567","broker_order_id":"mcp-paper-real","idempotency_key":"mcp-injected-cancel"})).await?;
    handle_paper_modify_with_runtime(&context,&runtime,&scopes,&json!({"account_id":"DU1234567","broker_order_id":"mcp-paper-real","quantity":"3","idempotency_key":"mcp-injected-modify"})).await?;
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 3);
    Ok(())
}
