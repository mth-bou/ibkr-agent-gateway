#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    config::PaperTradingConfig,
    cpapi::{ClientPortalClient, ClientPortalLiveWriter, ClientPortalPaperWriter},
    domain::{AccountId, ContractId, CurrencyCode, ErrorCode, OrderSide, PreviewOrderType},
    orders::{IdempotencyKey, LiveOrderWriter, PaperOrderWriter},
};
use rust_decimal::Decimal;
use serde_json::json;
use url::Url;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
type TestResult = Result<(), Box<dyn std::error::Error>>;

fn client(server: &MockServer) -> Result<ClientPortalClient, Box<dyn std::error::Error>> {
    Ok(ClientPortalClient::new(Url::parse(&server.uri())?, false)?)
}

fn paper(server: &MockServer) -> Result<ClientPortalPaperWriter, Box<dyn std::error::Error>> {
    Ok(
        ClientPortalPaperWriter::new(client(server)?).with_paper_config(PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU1234567")],
        }),
    )
}

#[tokio::test]
async fn malformed_tickets_are_refused_before_any_http_call() -> TestResult {
    let server = MockServer::start().await;
    let live = ClientPortalLiveWriter::new(client(&server)?);
    let paper = paper(&server)?;
    let key = IdempotencyKey::new("order")?;
    for case in [
        "negative contract",
        "zero contract",
        "padded contract",
        "overlong contract",
        "invalid contract",
        "quantity",
        "price",
        "extra stop",
        "extra trailing",
        "extra limit",
        "missing threshold",
        "mixed currencies",
        "empty trail",
        "ambiguous trail",
        "invalid percent",
        "invalid threshold",
    ] {
        let mut order = live::validated_order(AccountId::from_static("DU1234567"))?;
        let mut price = order.limit_price.clone().ok_or("price")?;
        match case {
            "negative contract" => order.contract_id = ContractId::from_static("-1"),
            "zero contract" => order.contract_id = ContractId::from_static("0"),
            "padded contract" => order.contract_id = ContractId::from_static("0265598"),
            "overlong contract" => {
                order.contract_id = ContractId::from_static("1111111111111111111")
            }
            "invalid contract" => order.contract_id = ContractId::from_static("not-an-id"),
            "quantity" => order.quantity.value = Decimal::ZERO,
            "price" => order.limit_price.as_mut().ok_or("limit")?.amount = -Decimal::ONE,
            "extra stop" => order.stop_price = Some(price),
            "extra trailing" => order.trailing_percent = Some(Decimal::ONE),
            "extra limit" => {
                order.order_type = PreviewOrderType::Stop;
                order.stop_price = Some(price);
            }
            "missing threshold" => order.order_type = PreviewOrderType::StopLimit,
            "mixed currencies" => {
                order.order_type = PreviewOrderType::StopLimit;
                price.currency = CurrencyCode::new("EUR").ok_or("EUR")?;
                order.stop_price = Some(price);
            }
            _ => {
                order.order_type = PreviewOrderType::TrailingStop;
                order.limit_price = None;
                match case {
                    "empty trail" => (),
                    "ambiguous trail" => {
                        order.trailing_amount = Some(price);
                        order.trailing_percent = Some(Decimal::ONE);
                    }
                    "invalid percent" => order.trailing_percent = Some(Decimal::ONE_HUNDRED),
                    _ => {
                        price.amount = Decimal::ZERO;
                        order.stop_price = Some(price);
                        order.trailing_percent = Some(Decimal::ONE);
                    }
                }
            }
        }
        assert_eq!(
            live.submit_live(&order, &key)
                .await
                .err()
                .map(|error| error.code),
            Some(ErrorCode::OrderValidationFailed),
            "{case}"
        );
        assert_eq!(
            paper
                .submit_paper(&order, &key)
                .await
                .err()
                .map(|error| error.code),
            Some(ErrorCode::OrderValidationFailed),
            "{case}"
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

#[tokio::test]
async fn sell_trailing_stop_keeps_its_initial_threshold() -> TestResult {
    let server = MockServer::start().await;
    let mut order = live::validated_order(AccountId::from_static("DU1234567"))?;
    order.side = OrderSide::Sell;
    order.order_type = PreviewOrderType::TrailingStop;
    order.stop_price = order.limit_price.take();
    order.trailing_percent = Some(Decimal::new(25, 1));
    Mock::given(method("POST")).and(path("/iserver/account/DU1234567/orders")).and(body_json(json!({
        "orders":[{"acctId":"DU1234567","conid":265598,"cOID":"trail","side":"SELL","orderType":"TRAIL","tif":"DAY","quantity":1,"price":100,"trailingType":"%","trailingAmt":2.5}]
    }))).respond_with(ResponseTemplate::new(200).set_body_json(json!([{"order_id":"23","order_status":"Submitted"}]))).expect(1).mount(&server).await;
    let result = paper(&server)?
        .submit_paper(&order, &IdempotencyKey::new("trail")?)
        .await?;
    assert_eq!(result.broker_order_id.as_str(), "23");
    Ok(())
}

fn quantity_change() -> ibkr_agent_gateway::testing::orders::OrderModifyFields {
    use ibkr_agent_gateway::testing::{domain::Quantity, orders::OrderModifyFields};
    OrderModifyFields {
        quantity: Some(Quantity::new(Decimal::from(2))),
        limit_price: None,
        stop_price: None,
        trailing_amount: None,
        trailing_percent: None,
        time_in_force: None,
    }
}

#[tokio::test]
async fn contradictory_acknowledgements_cannot_confirm_writes() -> TestResult {
    use ibkr_agent_gateway::testing::{
        audit::{AuditHmacKey, SqliteAuditWriter},
        domain::BrokerOrderId,
    };
    use std::sync::Arc;
    let order = live::validated_order(AccountId::from_static("DU1234567"))?;
    let key = IdempotencyKey::new("order")?;
    let target = BrokerOrderId::from_static("23");
    for extra in [
        json!({"account":"DU9999999"}),
        json!({"acctId":"DU9999999"}),
        json!({"messageIds":["warning"]}),
        json!({"message":["warning"]}),
        json!({"order_status":false,"msg":"Request was submitted"}),
        json!({"order_status":"  "}),
    ] {
        let server = MockServer::start().await;
        let db =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let writer = paper(&server)?.with_ticket_store(db);
        let mut reply = json!({"order_id":"23","order_status":"Submitted"});
        reply
            .as_object_mut()
            .ok_or("reply")?
            .extend(extra.as_object().ok_or("extra")?.clone());
        let target_path = "/iserver/account/DU1234567/order/23";
        let submit_path = "/iserver/account/DU1234567/orders";
        Mock::given(method("POST"))
            .and(path(submit_path))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"order_id":"23","order_status":"Submitted"}])),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(submit_path))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([reply])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(target_path))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([reply])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(target_path))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .expect(1)
            .mount(&server)
            .await;
        writer.submit_paper(&order, &key).await?;
        let live = ClientPortalLiveWriter::new(client(&server)?);
        let submit = live.submit_live(&order, &key).await;
        let modify = writer
            .modify_paper(&order.account_id, &target, &quantity_change(), &key)
            .await;
        let cancel = live.cancel_live(&order.account_id, &target, &key).await;
        for error in [submit.err(), modify.err(), cancel.err()] {
            assert_eq!(
                error.map(|e| e.code),
                Some(ErrorCode::BrokerResponseInvalid),
                "{extra}"
            );
        }
        // A contradictory modification cannot make its proposed ticket reusable.
        assert!(
            writer
                .modify_paper(&order.account_id, &target, &quantity_change(), &key)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn open_order_does_not_confirm_a_modification_or_cancellation() -> TestResult {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalPurpose,
        audit::{AuditHmacKey, SqliteAuditWriter},
        orders::{
            IdempotencyStore, LiveCancelRequest, LiveModifyRequest, cancel_live_order,
            modify_live_order,
        },
    };
    use std::sync::Arc;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/U1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"23","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    for verb in ["POST", "DELETE"] {
        Mock::given(method(verb))
            .and(path("/iserver/account/U1234567/order/23"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"order_id":"23","order_status":"Open"})),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let db =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let writer = ClientPortalLiveWriter::new(client(&server)?).with_ticket_store(db);
    let submit = live::live_submit_request()?;
    let broker_order_id = writer
        .submit_live(&submit.order, &submit.idempotency_key)
        .await?
        .broker_order_id;
    let cancel = LiveCancelRequest {
        account_id: submit.order.account_id.clone(),
        broker_order_id: broker_order_id.clone(),
        idempotency_key: IdempotencyKey::new("cancel")?,
        live_config: submit.live_config.clone(),
        live_scope_granted: true,
        kill_switch: submit.kill_switch.clone(),
        audit_available: true,
        migration_checklist: submit.migration_checklist.clone(),
    };
    let mut replacement = live::live_submit_request()?;
    replacement.approval.purpose = ApprovalPurpose::LiveModify(broker_order_id.clone());
    let changes = quantity_change();
    replacement.order.quantity = changes.quantity.clone().ok_or("quantity")?;
    let mut modify = LiveModifyRequest {
        account_id: replacement.order.account_id.clone(),
        broker_order_id,
        idempotency_key: IdempotencyKey::new("modify")?,
        changes,
        approved_order: replacement.order,
        approval: replacement.approval,
        live_config: replacement.live_config,
        live_scope_granted: true,
        kill_switch: replacement.kill_switch,
        audit_available: true,
        live_limit_context: replacement.live_limit_context,
        migration_checklist: replacement.migration_checklist,
    };
    let registry = live::live_policy_registry()?;
    let mut store = IdempotencyStore::default();
    for code in [
        ErrorCode::BrokerResponseInvalid,
        ErrorCode::PaperIdempotencyConflict,
    ] {
        let result = modify_live_order(modify.clone(), &writer, &registry, &mut store).await;
        assert_eq!(result.err().map(|error| error.code), Some(code));
    }
    modify.idempotency_key = IdempotencyKey::new("another-modify")?;
    let result = modify_live_order(modify, &writer, &registry, &mut store).await;
    assert_eq!(
        result.err().map(|error| error.code),
        Some(ErrorCode::ApprovalConsumed)
    );
    for code in [
        ErrorCode::BrokerResponseInvalid,
        ErrorCode::PaperIdempotencyConflict,
    ] {
        let result = cancel_live_order(cancel.clone(), &writer, &mut store).await;
        assert_eq!(result.err().map(|error| error.code), Some(code));
    }
    Ok(())
}
