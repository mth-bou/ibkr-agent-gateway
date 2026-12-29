#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/cli_home.rs"]
mod cli_home;

use ibkr_agent_gateway::testing::{
    audit::{AuditHmacKey, SqliteAuditWriter},
    auth::{ORDERS_PREVIEW, ScopeSet},
    backend::{FakeBackend, FakeFixtureStore},
    domain::{ErrorCode, OrderPreviewId, TimeInForce},
    mcp::order_workflows::{McpOrderWorkflowContext, handle_order_preview},
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn mcp_preview_accepts_stop_stop_limit_and_trailing_stop()
-> Result<(), Box<dyn std::error::Error>> {
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &writer,
    };
    let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;

    let stop = handle_order_preview(
        &context,
        &scopes,
        &json!({
            "account_id": "DU1234567",
            "symbol": "AAPL",
            "side": "sell",
            "quantity": "1",
            "order_type": "stop",
            "stop_price": "95",
            "time_in_force": "day"
        }),
    )
    .await?;
    let stop_id = stop["preview_id"]
        .as_str()
        .ok_or("preview id should be serialized")?;
    let stop_record = writer
        .load_order_preview(&ibkr_agent_gateway::testing::domain::OrderPreviewId::parse(
            stop_id,
        )?)
        .await?
        .ok_or("preview record should be stored")?;
    assert_eq!(
        stop_record.validated_order.order_type,
        ibkr_agent_gateway::testing::domain::PreviewOrderType::Stop
    );
    assert!(stop_record.validated_order.stop_price.is_some());

    let stop_limit = handle_order_preview(
        &context,
        &scopes,
        &json!({
            "account_id": "DU1234567",
            "symbol": "AAPL",
            "side": "sell",
            "quantity": "1",
            "order_type": "stop_limit",
            "stop_price": "95",
            "limit_price": "94.50",
            "time_in_force": "day"
        }),
    )
    .await?;
    assert!(stop_limit["preview_id"].is_string());

    let trailing = handle_order_preview(
        &context,
        &scopes,
        &json!({
            "account_id": "DU1234567",
            "symbol": "AAPL",
            "side": "sell",
            "quantity": "1",
            "order_type": "trailing_stop",
            "trailing_amount": "2.5",
            "time_in_force": "day"
        }),
    )
    .await?;
    assert!(trailing["preview_id"].is_string());
    assert_eq!(
        trailing.get("estimated_cost"),
        Some(&serde_json::Value::Null)
    );

    let mut args = json!({
        "account_id":"DU1234567","symbol":"AAPL","side":"sell","quantity":"10",
        "order_type":"trailing_stop","trailing_percent":"2.5","time_in_force":"gtc"
    });
    let percent = handle_order_preview(&context, &scopes, &args).await?;
    assert_eq!(
        percent.get("estimated_cost"),
        Some(&serde_json::Value::Null)
    );
    assert!(
        percent["warnings"]
            .as_array()
            .ok_or("warnings")?
            .iter()
            .any(|value| value
                .as_str()
                .is_some_and(|text| text.contains("trailing offset")))
    );
    let id = OrderPreviewId::parse(percent["preview_id"].as_str().ok_or("preview")?)?;
    let record = writer
        .load_order_preview(&id)
        .await?
        .ok_or("stored preview")?;
    assert!(record.preview.estimated_cost.is_none());
    assert_eq!(
        record.validated_order.trailing_percent,
        Some(rust_decimal::Decimal::new(25, 1))
    );
    assert_eq!(
        record.validated_order.time_in_force,
        TimeInForce::GoodTillCancelled
    );
    for value in ["0", "-1", "100", "101"] {
        args["trailing_percent"] = json!(value);
        assert!(
            handle_order_preview(&context, &scopes, &args)
                .await
                .is_err()
        );
    }
    args["trailing_percent"] = json!("2.5");
    args["trailing_amount"] = json!("2");
    assert!(
        handle_order_preview(&context, &scopes, &args)
            .await
            .is_err()
    );

    Ok(())
}

#[tokio::test]
async fn mcp_preview_refuses_market_and_missing_stop_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &writer,
    };
    let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;

    let market = handle_order_preview(
        &context,
        &scopes,
        &json!({
            "account_id": "DU1234567",
            "symbol": "AAPL",
            "side": "buy",
            "quantity": "1",
            "order_type": "market",
            "time_in_force": "day"
        }),
    )
    .await
    .err()
    .ok_or("market preview should be refused")?;
    assert_eq!(market.code, ErrorCode::OrderPolicyRefused);

    let missing_stop = handle_order_preview(
        &context,
        &scopes,
        &json!({
            "account_id": "DU1234567",
            "symbol": "AAPL",
            "side": "sell",
            "quantity": "1",
            "order_type": "stop",
            "time_in_force": "day"
        }),
    )
    .await
    .err()
    .ok_or("stop preview without stop price should be refused")?;
    assert_eq!(missing_stop.code, ErrorCode::OrderValidationFailed);

    Ok(())
}

#[test]
fn cli_preview_supports_percentage_trails_and_validates_the_order_shape()
-> Result<(), Box<dyn std::error::Error>> {
    let home = cli_home::Home::new()?;
    let command = |options: &[&str]| {
        home.command(env!("CARGO_BIN_EXE_ibkr-agent"))
            .args([
                "orders",
                "preview",
                "--enable-preview",
                "--account",
                "DU1234567",
                "--symbol",
                "AAPL",
                "--side",
                "sell",
                "--quantity",
                "1",
                "--time-in-force",
                "gtc",
                "--json",
            ])
            .args(options)
            .output()
    };
    for options in [
        &["--order-type", "trailing-stop", "--trailing-percent", "2.5"][..],
        &["--order-type", "trailing-stop", "--trailing-amount", "3"],
        &["--order-type", "stop", "--stop-price", "95"],
        &[
            "--order-type",
            "stop-limit",
            "--stop-price",
            "95",
            "--limit-price",
            "94",
        ],
    ] {
        let output = command(options)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(
            result["estimated_cost"].is_null(),
            options[1] == "trailing-stop"
        );
        assert_eq!(result["account_mode"], "paper");
    }
    for options in [
        &["--order-type", "trailing-stop", "--trailing-percent", "100"][..],
        &[
            "--order-type",
            "trailing-stop",
            "--trailing-percent",
            "2",
            "--trailing-amount",
            "2",
        ],
        &[
            "--order-type",
            "trailing-stop",
            "--trailing-percent",
            "2",
            "--limit-price",
            "10",
        ],
        &["--limit-price", "100", "--trailing-percent", "2"],
        &["--limit-price", "100", "--stop-price", "90"],
    ] {
        assert!(!command(options)?.status.success(), "{options:?}");
    }
    Ok(())
}
