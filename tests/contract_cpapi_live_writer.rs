//! Contract tests for [`ClientPortalLiveWriter`] against a mocked Client
//! Portal Gateway. Covers the happy path, the reply-chain protocol, the
//! reply-chain depth limit, market-order refusal, missing-limit refusal,
//! and cancel-response parsing.

use ibkr_agent_gateway::testing::cpapi::{ClientPortalClient, ClientPortalLiveWriter};
use ibkr_agent_gateway::testing::domain::{
    AccountId, AssetClass, BrokerOrderId, ContractId, CurrencyCode, ErrorCode, GatewayError, Money,
    OrderIntentId, OrderSide, PreviewOrderType, Quantity, TimeInForce, ValidatedOrder,
    ValidatedOrderId,
};
use ibkr_agent_gateway::testing::orders::{IdempotencyKey, LiveOrderWriter, OrderModifyFields};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use url::Url;
use wiremock::matchers::{body_partial_json, header, method, path};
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
        preview_id: ibkr_agent_gateway::testing::domain::OrderPreviewId::new(),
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
async fn submit_returns_broker_order_id_on_happy_path() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .and(header("content-type", "application/json"))
        .and(body_partial_json(json!({
            "orders": [{
                "acctId": "DU1234567",
                "cOID": "idem-key-1",
                "conid": 265598,
                "orderType": "LMT",
                "side": "BUY",
                "tif": "DAY",
            }]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "order_id": "1234567890",
                "order_status": "Submitted",
                "encrypt_message": "0"
            }
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let order = limit_order()?;
    let key = IdempotencyKey::new("idem-key-1")?;
    let receipt = writer.submit_live(&order, &key).await?;
    assert_eq!(receipt.broker_order_id.as_str(), "1234567890");
    assert_eq!(receipt.broker_status.as_deref(), Some("Submitted"));
    Ok(())
}

#[tokio::test]
async fn submit_accepts_numeric_order_id() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "order_id": 42, "order_status": "PreSubmitted" }
        ])))
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let order = limit_order()?;
    let key = IdempotencyKey::new("idem-numeric")?;
    let receipt = writer.submit_live(&order, &key).await?;
    assert_eq!(receipt.broker_order_id.as_str(), "42");
    Ok(())
}

#[tokio::test]
async fn submit_follows_reply_chain_to_confirmation() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": "reply-1",
                "message": ["The price exceeds the daily NAV percentage limit"],
                "isSuppressed": false
            }
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/iserver/reply/reply-1"))
        .and(body_partial_json(json!({ "confirmed": true })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "order_id": "999", "order_status": "Submitted" }
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let order = limit_order()?;
    let key = IdempotencyKey::new("idem-reply")?;
    let receipt = writer.submit_live(&order, &key).await?;
    assert_eq!(receipt.broker_order_id.as_str(), "999");
    Ok(())
}

#[tokio::test]
async fn submit_refuses_when_reply_chain_exceeds_limit() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": "reply-a", "message": ["w1"], "isSuppressed": false }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/iserver/reply/reply-a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": "reply-b", "message": ["w2"], "isSuppressed": false }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/iserver/reply/reply-b"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": "reply-c", "message": ["w3"], "isSuppressed": false }
        ])))
        .expect(0)
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::with_max_reply_rounds(client(&server)?, 1);
    let order = limit_order()?;
    let key = IdempotencyKey::new("idem-loop")?;
    let result = writer.submit_live(&order, &key).await;
    let Err(error) = result else {
        return Err("reply chain depth limit must refuse".into());
    };
    assert_eq!(error.code, ErrorCode::BrokerResponseInvalid);
    Ok(())
}

#[tokio::test]
async fn submit_refuses_market_orders() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let mut order = limit_order()?;
    order.order_type = PreviewOrderType::Market;
    let key = IdempotencyKey::new("idem-market")?;
    let result = writer.submit_live(&order, &key).await;
    let Err(error) = result else {
        return Err("market orders must be refused".into());
    };
    assert_eq!(error.code, ErrorCode::OrderValidationFailed);
    Ok(())
}

#[tokio::test]
async fn submit_refuses_missing_limit_price() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let mut order = limit_order()?;
    order.limit_price = None;
    let key = IdempotencyKey::new("idem-missing-limit")?;
    let result = writer.submit_live(&order, &key).await;
    let Err(error) = result else {
        return Err("missing limit price must be refused".into());
    };
    assert_eq!(error.code, ErrorCode::OrderValidationFailed);
    Ok(())
}

#[tokio::test]
async fn modify_posts_bounded_changes() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/order/1234567890"))
        .and(wiremock::matchers::body_json(json!({
                "acctId": "DU1234567",
                "cOID": "submit-before-modify",
                "conid": 265598, "orderType": "LMT", "side": "BUY",
                "quantity": 5,
                "price": 125,
                "tif": "GTC"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "order_id": "1234567890",
            "order_status": "Submitted"
        }])))
        .expect(1)
        .mount(&server)
        .await;

    let Some(currency) = CurrencyCode::new("USD") else {
        return Err("USD should be valid".into());
    };
    let writer = ClientPortalLiveWriter::new(client(&server)?);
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
        .submit_live(
            &limit_order()?,
            &IdempotencyKey::new("submit-before-modify")?,
        )
        .await?;
    let key = IdempotencyKey::new("modify-key-1")?;
    let receipt = writer
        .modify_live(
            &AccountId::from_static("DU1234567"),
            &BrokerOrderId::from_static("1234567890"),
            &OrderModifyFields {
                quantity: Some(Quantity::new(Decimal::new(5, 0))),
                limit_price: Some(Money {
                    amount: Decimal::new(125, 0),
                    currency,
                }),
                stop_price: None,
                time_in_force: Some(TimeInForce::GoodTillCancelled),
                trailing_amount: None,
                trailing_percent: None,
            },
            &key,
        )
        .await?;

    assert_eq!(receipt.broker_order_id.as_str(), "1234567890");
    assert!(receipt.accepted);
    assert_eq!(receipt.broker_status.as_deref(), Some("Submitted"));
    Ok(())
}

#[tokio::test]
async fn modify_refuses_ambiguous_stop_and_trailing_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let Some(currency) = CurrencyCode::new("USD") else {
        return Err("USD should be valid".into());
    };
    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let error = writer
        .modify_live(
            &AccountId::from_static("DU1234567"),
            &BrokerOrderId::from_static("1234567890"),
            &OrderModifyFields {
                quantity: None,
                limit_price: None,
                stop_price: Some(Money {
                    amount: Decimal::new(120, 0),
                    currency: currency.clone(),
                }),
                time_in_force: None,
                trailing_amount: Some(Money {
                    amount: Decimal::new(2, 0),
                    currency,
                }),
                trailing_percent: None,
            },
            &IdempotencyKey::new("modify-ambiguous")?,
        )
        .await
        .err()
        .ok_or("ambiguous modify should refuse before broker call")?;

    assert_eq!(error.code, ErrorCode::OrderValidationFailed);
    Ok(())
}

#[tokio::test]
async fn submit_surfaces_session_required_on_401() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let order = limit_order()?;
    let key = IdempotencyKey::new("idem-401")?;
    let result = writer.submit_live(&order, &key).await;
    let Err(error) = result else {
        return Err("401 must be surfaced".into());
    };
    assert_eq!(error.code, ErrorCode::BrokerSessionRequired);
    Ok(())
}

#[tokio::test]
async fn cancel_returns_receipt_for_pending_cancel() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/1234567890"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "msg": "Request was submitted",
            "order_id": "1234567890",
            "order_status": "PendingCancel",
            "conid": 265598
        })))
        .expect(1)
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let key = IdempotencyKey::new("idem-cancel")?;
    let receipt = writer
        .cancel_live(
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
async fn cancel_marks_unaccepted_status_as_not_accepted() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/777"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "order_id": "777",
            "order_status": "Filled"
        })))
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let key = IdempotencyKey::new("idem-cancel-filled")?;
    let receipt = writer
        .cancel_live(
            &AccountId::from_static("DU1234567"),
            &BrokerOrderId::from_static("777"),
            &key,
        )
        .await?;
    assert!(!receipt.accepted);
    Ok(())
}

#[tokio::test]
async fn submit_serializes_decimal_quantity_and_price_as_numbers()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .and(body_partial_json(json!({
            "orders": [{
                "quantity": 10,
                "price": 123.45
            }]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "order_id": "1", "order_status": "Submitted" }
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let order = limit_order()?;
    let key = IdempotencyKey::new("idem-decimal")?;
    let _ = writer.submit_live(&order, &key).await?;
    Ok(())
}

#[tokio::test]
async fn submit_surfaces_broker_error_response_with_explicit_error_field()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "error": "Order is not allowed during off-hours" }
        ])))
        .mount(&server)
        .await;

    let writer = ClientPortalLiveWriter::new(client(&server)?);
    let order = limit_order()?;
    let key = IdempotencyKey::new("idem-error")?;
    let result = writer.submit_live(&order, &key).await;
    let Err(error) = result else {
        return Err("broker error field must surface".into());
    };
    assert_eq!(error.code, ErrorCode::BrokerResponseInvalid);
    assert!(error.message.contains("off-hours"));
    let _: Value = json!({});
    Ok(())
}

#[tokio::test]
async fn live_reply_limit_counts_confirmations_and_accepts_the_final_acknowledgement()
-> Result<(), Box<dyn std::error::Error>> {
    for max in [0, 1] {
        let server = MockServer::start().await;
        let initial = if max == 0 {
            json!([{"order_id":"123", "order_status":"Submitted"}])
        } else {
            json!([{"id":"warning"}])
        };
        Mock::given(method("POST"))
            .and(path("/iserver/account/DU1234567/orders"))
            .respond_with(ResponseTemplate::new(200).set_body_json(initial))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/iserver/reply/warning"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"order_id":"123", "order_status":"Submitted"}])),
            )
            .expect(max as u64)
            .mount(&server)
            .await;
        let writer = ClientPortalLiveWriter::with_max_reply_rounds(client(&server)?, max);
        assert_eq!(
            writer
                .submit_live(&limit_order()?, &IdempotencyKey::new("reply-bound")?)
                .await?
                .broker_order_id
                .as_str(),
            "123"
        );
    }
    Ok(())
}

#[tokio::test]
async fn paper_reply_limit_never_confirms_beyond_the_configured_count()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig, cpapi::ClientPortalPaperWriter, orders::PaperOrderWriter,
    };
    for max in [0, 1] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/iserver/account/DU1234567/orders"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id":"warning"}])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/iserver/reply/warning"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id":"warning"}])))
            .expect(max as u64)
            .mount(&server)
            .await;
        let writer = ClientPortalPaperWriter::with_max_reply_rounds(client(&server)?, max)
            .with_paper_config(PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![AccountId::from_static("DU1234567")],
            });
        assert!(
            writer
                .submit_paper(&limit_order()?, &IdempotencyKey::new("reply-bound")?)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn cancel_does_not_accept_arbitrary_messages_or_invalid_echoed_identifiers()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig, cpapi::ClientPortalPaperWriter, orders::PaperOrderWriter,
    };
    for body in [
        json!({"msg":null}),
        json!({"msg":"Rejected"}),
        json!({"msg":true}),
        json!({"msg":"Request was submitted","order_id":null}),
        json!({"order_id":"foreign","order_status":"Cancelled"}),
        json!({"error":"refused","order_id":"123","order_status":"Cancelled"}),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/iserver/account/DU1234567/order/123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(2)
            .mount(&server)
            .await;
        let live = ClientPortalLiveWriter::new(client(&server)?);
        let paper = ClientPortalPaperWriter::with_config(
            client(&server)?,
            PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![AccountId::from_static("DU1234567")],
            },
        );
        let key = IdempotencyKey::new("cancel-validation")?;
        let live_outcome = live
            .cancel_live(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("123"),
                &key,
            )
            .await;
        let paper_outcome = paper
            .cancel_paper(
                &AccountId::from_static("DU1234567"),
                &BrokerOrderId::from_static("123"),
                &key,
            )
            .await;
        assert!(!live_outcome.is_ok_and(|receipt| receipt.accepted));
        assert!(!paper_outcome.is_ok_and(|receipt| receipt.accepted));
    }
    Ok(())
}

#[tokio::test]
async fn cpapi_cancel_refuses_bulk_sentinel_and_nonpositive_or_ambiguous_targets()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig, cpapi::ClientPortalPaperWriter, orders::PaperOrderWriter,
    };
    let server = MockServer::start().await;
    Mock::given(method("DELETE")).respond_with(|request: &wiremock::Request| {
        ResponseTemplate::new(200).set_body_json(json!({"order_id":request.url.path_segments().and_then(|mut parts| parts.next_back()),"order_status":"Cancelled"}))
    }).mount(&server).await;
    let live = ClientPortalLiveWriter::new(client(&server)?);
    let paper = ClientPortalPaperWriter::with_config(
        client(&server)?,
        PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU1234567")],
        },
    );
    for id in [
        "-1",
        "0",
        "000",
        "-2",
        "-01",
        " 1",
        "1.0",
        "1e2",
        "abc",
        "18446744073709551615",
    ] {
        let id = BrokerOrderId::new(id).ok_or("id")?;
        let key = IdempotencyKey::new("single-cancel-only")?;
        assert!(
            live.cancel_live(&AccountId::from_static("DU1234567"), &id, &key)
                .await
                .is_err()
        );
        assert!(
            paper
                .cancel_paper(&AccountId::from_static("DU1234567"), &id, &key)
                .await
                .is_err()
        );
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
