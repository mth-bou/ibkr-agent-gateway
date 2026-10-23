#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::{
    audit::{AuditHmacKey, SqliteAuditWriter},
    auth::{ORDERS_PAPER_MODIFY, ScopeSet},
    backend::{FakeBackend, FakeFixtureStore},
    domain::ErrorCode,
    mcp::order_workflows::{McpOrderWorkflowContext, handle_paper_modify},
    orders::PaperOrderLifecycleStatus,
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn mcp_paper_modify_records_and_replays_idempotency() -> Result<(), Box<dyn std::error::Error>>
{
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &writer,
    };
    let scopes = ScopeSet::local_with_paper([ORDERS_PAPER_MODIFY])?;
    let args = json!({
        "account_id": "DU1234567",
        "broker_order_id": "paper-order-1",
        "idempotency_key": "paper-modify-1",
        "limit_price": "124.50"
    });

    let first = handle_paper_modify(&context, &scopes, &args).await?;
    let replay = handle_paper_modify(&context, &scopes, &args).await?;

    assert_eq!(first, replay);
    assert_eq!(first["account_id"], "DU1234567");
    assert_eq!(first["broker_order_id"], "paper-order-1");
    assert_eq!(
        serde_json::from_value::<PaperOrderLifecycleStatus>(first["status"].clone())?,
        PaperOrderLifecycleStatus::Open
    );
    Ok(())
}

#[tokio::test]
async fn mcp_paper_modify_refuses_empty_change_set() -> Result<(), Box<dyn std::error::Error>> {
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &writer,
    };
    let scopes = ScopeSet::local_with_paper([ORDERS_PAPER_MODIFY])?;

    let error = handle_paper_modify(
        &context,
        &scopes,
        &json!({
            "account_id": "DU1234567",
            "broker_order_id": "paper-order-1",
            "idempotency_key": "paper-modify-empty"
        }),
    )
    .await
    .err()
    .ok_or("empty modify should fail")?;

    assert_eq!(error.code, ErrorCode::OrderValidationFailed);
    Ok(())
}

struct ForeignWriter;

#[async_trait::async_trait]
impl ibkr_agent_gateway::testing::orders::PaperOrderWriter for ForeignWriter {
    async fn submit_paper(
        &self,
        _: &ibkr_agent_gateway::testing::domain::ValidatedOrder,
        _: &ibkr_agent_gateway::testing::orders::IdempotencyKey,
    ) -> Result<
        ibkr_agent_gateway::testing::orders::PaperSubmitReceipt,
        ibkr_agent_gateway::testing::domain::GatewayError,
    > {
        unreachable!("submit is outside this regression")
    }
    async fn cancel_paper(
        &self,
        _: &ibkr_agent_gateway::testing::domain::AccountId,
        _: &ibkr_agent_gateway::testing::domain::BrokerOrderId,
        _: &ibkr_agent_gateway::testing::orders::IdempotencyKey,
    ) -> Result<
        ibkr_agent_gateway::testing::orders::PaperCancelReceipt,
        ibkr_agent_gateway::testing::domain::GatewayError,
    > {
        Ok(ibkr_agent_gateway::testing::orders::PaperCancelReceipt {
            broker_order_id: ibkr_agent_gateway::testing::domain::BrokerOrderId::from_static(
                "foreign",
            ),
            accepted: true,
            broker_status: Some("Cancelled".into()),
        })
    }
    async fn modify_paper(
        &self,
        _: &ibkr_agent_gateway::testing::domain::AccountId,
        _: &ibkr_agent_gateway::testing::domain::BrokerOrderId,
        _: &ibkr_agent_gateway::testing::orders::OrderModifyFields,
        _: &ibkr_agent_gateway::testing::orders::IdempotencyKey,
    ) -> Result<
        ibkr_agent_gateway::testing::orders::PaperModifyReceipt,
        ibkr_agent_gateway::testing::domain::GatewayError,
    > {
        Ok(ibkr_agent_gateway::testing::orders::PaperModifyReceipt {
            broker_order_id: ibkr_agent_gateway::testing::domain::BrokerOrderId::from_static(
                "foreign",
            ),
            accepted: true,
            broker_status: Some("Submitted".into()),
        })
    }
}

#[tokio::test]
async fn paper_services_reject_foreign_receipts_and_keep_replays_blocked()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig,
        domain::{AccountId, BrokerOrderId, Quantity},
        orders::{
            IdempotencyKey, IdempotencyStore, OrderModifyFields, PaperCancelRequest,
            PaperModifyRequest, cancel_paper_order, modify_paper_order,
        },
    };
    let account_id = AccountId::from_static("DU1234567");
    let config = PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![account_id.clone()],
    };
    let mut store = IdempotencyStore::default();
    let cancel = PaperCancelRequest {
        account_id: account_id.clone(),
        broker_order_id: BrokerOrderId::from_static("expected"),
        idempotency_key: IdempotencyKey::new("foreign-cancel")?,
        paper_config: config.clone(),
    };
    assert_eq!(
        cancel_paper_order(cancel.clone(), &ForeignWriter, &mut store)
            .await
            .err()
            .ok_or("foreign cancel accepted")?
            .code,
        ErrorCode::BrokerResponseInvalid
    );
    assert_eq!(
        cancel_paper_order(cancel, &ForeignWriter, &mut store)
            .await
            .err()
            .ok_or("uncertain cancel replayed")?
            .code,
        ErrorCode::PaperIdempotencyConflict
    );
    let modify = PaperModifyRequest {
        account_id,
        broker_order_id: BrokerOrderId::from_static("expected"),
        changes: OrderModifyFields {
            quantity: Some(Quantity::new(rust_decimal::Decimal::ONE)),
            limit_price: None,
            stop_price: None,
            time_in_force: None,
            trailing_amount: None,
            trailing_percent: None,
        },
        idempotency_key: IdempotencyKey::new("foreign-modify")?,
        paper_config: config,
    };
    assert_eq!(
        modify_paper_order(modify.clone(), &ForeignWriter, &mut store)
            .await
            .err()
            .ok_or("foreign modify accepted")?
            .code,
        ErrorCode::BrokerResponseInvalid
    );
    assert_eq!(
        modify_paper_order(modify, &ForeignWriter, &mut store)
            .await
            .err()
            .ok_or("uncertain modify replayed")?
            .code,
        ErrorCode::PaperIdempotencyConflict
    );
    Ok(())
}

#[tokio::test]
async fn paper_modify_validates_changes_before_calling_custom_writers()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig,
        domain::{AccountId, BrokerOrderId, CurrencyCode, Money, Quantity},
        orders::{
            IdempotencyKey, IdempotencyStore, OrderModifyFields, PaperModifyRequest,
            modify_paper_order,
        },
    };
    use rust_decimal::Decimal;
    let currency = CurrencyCode::new("USD").ok_or("currency")?;
    let base = OrderModifyFields {
        quantity: Some(Quantity::new(Decimal::ONE)),
        limit_price: None,
        stop_price: None,
        time_in_force: None,
        trailing_amount: None,
        trailing_percent: None,
    };
    let mut zero_quantity = base.clone();
    zero_quantity.quantity = Some(Quantity::new(Decimal::ZERO));
    let mut negative_price = base.clone();
    negative_price.limit_price = Some(Money {
        amount: -Decimal::ONE,
        currency: currency.clone(),
    });
    let mut zero_stop = base.clone();
    zero_stop.stop_price = Some(Money {
        amount: Decimal::ZERO,
        currency: currency.clone(),
    });
    let mut bad_percent = base.clone();
    bad_percent.trailing_percent = Some(Decimal::ONE_HUNDRED);
    let mut mixed_currency = base.clone();
    mixed_currency.limit_price = Some(Money {
        amount: Decimal::ONE,
        currency: currency.clone(),
    });
    mixed_currency.stop_price = Some(Money {
        amount: Decimal::ONE,
        currency: CurrencyCode::new("EUR").ok_or("currency")?,
    });
    let mut ambiguous = base;
    ambiguous.stop_price = Some(Money {
        amount: Decimal::ONE,
        currency,
    });
    ambiguous.trailing_percent = Some(Decimal::ONE);
    for changes in [
        zero_quantity,
        negative_price,
        zero_stop,
        bad_percent,
        mixed_currency,
        ambiguous,
    ] {
        let request = PaperModifyRequest {
            account_id: AccountId::from_static("DU1234567"),
            broker_order_id: BrokerOrderId::from_static("expected"),
            changes,
            idempotency_key: IdempotencyKey::new("invalid-custom-change")?,
            paper_config: PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![AccountId::from_static("DU1234567")],
            },
        };
        let error = modify_paper_order(request, &ForeignWriter, &mut IdempotencyStore::default())
            .await
            .err()
            .ok_or("invalid changes accepted")?;
        assert_eq!(error.code, ErrorCode::OrderValidationFailed);
    }
    Ok(())
}
