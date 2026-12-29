use super::*;
use crate::internal::{
    audit::AuditHmacKey,
    backend::{FakeBackend, FakeFixtureStore},
    domain::{AccountId, AuditEventId},
    orders::create_order_preview,
};
use serde_json::json;
use std::sync::Arc;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn malformed_optional_fields_never_produce_a_partial_order_modification() -> TestResult {
    let unchanged = parse_modify_fields(&json!({"quantity":"2","trailing_amount":"0.10"}))?;
    assert_eq!(
        unchanged
            .trailing_amount
            .ok_or("missing trail")?
            .currency
            .as_str(),
        "USD"
    );
    for (field, invalid) in [
        ("quantity", json!(1)),
        ("currency", Value::Null),
        ("time_in_force", json!(true)),
        ("limit_price", json!(100)),
        ("stop_price", json!({})),
        ("trailing_amount", json!(0.10)),
        ("trailing_percent", json!([1])),
    ] {
        let mut args = json!({"quantity":"2","time_in_force":"gtc"});
        args[field] = invalid;
        assert_eq!(
            parse_modify_fields(&args).err().map(|error| error.code),
            Some(ErrorCode::OrderValidationFailed),
            "{field} was ignored"
        );
    }
    Ok(())
}

async fn fixture(
    account: &'static str,
) -> Result<(SqliteAuditWriter, PaperTradingConfig, ScopeSet, Value), GatewayError> {
    let db =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let config = PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![AccountId::from_static(account)],
    };
    let scopes = ScopeSet::local_with_paper([ORDERS_PREVIEW, ORDERS_PAPER_SUBMIT])?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let preview = handle_order_preview(
        &McpOrderWorkflowContext {
            backend: &backend,
            audit_writer: &db,
        },
        &scopes,
        &json!({
            "account_id": account, "symbol": "AAPL", "side": "buy", "quantity": "2",
            "order_type": "limit", "limit_price": "100", "time_in_force": "day",
        }),
    )
    .await?;
    Ok((
        db,
        config,
        scopes,
        json!({"preview_id":preview["preview_id"]}),
    ))
}

#[tokio::test]
async fn paper_runtime_never_routes_live_or_generic_submit_tools() -> TestResult {
    let (db, config, scopes, _) = fixture("DU1234567").await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &db,
    };
    let runtime = McpPaperOrderRuntime {
        config: &config,
        writer: &LocalCandidatePaperWriter,
    };
    for name in ["ibkr_live_order_submit", "ibkr_order_submit"] {
        let result =
            handle_order_workflow_tool_with_runtime(&context, &runtime, &scopes, name, &json!({}))
                .await;
        assert_eq!(
            result.err().map(|e| e.code),
            Some(ErrorCode::ReadonlyWriteForbidden)
        );
    }
    Ok(())
}

#[tokio::test]
async fn repeated_simulations_leave_no_broker_order_or_reusable_approval() -> TestResult {
    let (db, config, scopes, args) = fixture("DU1234567").await?;
    let first = handle_paper_simulation(&db, &config, &scopes, &args).await?;
    let second = handle_paper_simulation(&db, &config, &scopes, &args).await?;
    assert_eq!(first, second);
    assert_eq!(first["simulation"], true);
    assert_eq!(first["broker_submitted"], false);
    assert_eq!(first["status"], "simulated");
    assert_eq!(first["preview_id"], args["preview_id"]);
    assert_eq!(first["estimated_cost"]["amount"], "200");
    assert!(first["simulation_id"].is_string());
    assert!(first.get("approval_id").is_none());
    assert!(first.get("broker_order_id").is_none());
    let records: i64 = sqlx_core::query_scalar::query_scalar(
        "SELECT (SELECT COUNT(*) FROM approval_records) + (SELECT COUNT(*) FROM order_idempotency_records)",
    ).fetch_one(db.test_pool()).await?;
    assert_eq!(records, 0);
    Ok(())
}

#[tokio::test]
async fn simulation_requires_both_scopes_and_a_configured_paper_account() -> TestResult {
    let (db, config, scopes, args) = fixture("DU1234567").await?;
    for scope in [ORDERS_PREVIEW, ORDERS_PAPER_SUBMIT] {
        let incomplete = ScopeSet::local_with_paper([scope])?;
        let err = handle_paper_simulation(&db, &config, &incomplete, &args)
            .await
            .err()
            .ok_or("missing scope")?;
        assert_eq!(err.code, ErrorCode::AuthMissingScope);
    }
    for denied in [
        PaperTradingConfig {
            enabled: false,
            ..config.clone()
        },
        PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("DU9999999")],
        },
    ] {
        let err = handle_paper_simulation(&db, &denied, &scopes, &args)
            .await
            .err()
            .ok_or("missing allowlist")?;
        assert_eq!(err.code, ErrorCode::PaperTradingDisabled);
    }
    let err = fixture("U1234567")
        .await
        .err()
        .ok_or("undiscovered account accepted")?;
    assert_eq!(err.code, ErrorCode::OrderPolicyRefused);

    let id = OrderPreviewId::parse(arg_string(&args, "preview_id")?)?;
    let mut order = db
        .load_order_preview(&id)
        .await?
        .ok_or("preview")?
        .validated_order;
    order.preview_id = OrderPreviewId::new();
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    db.append_order_preview_for_mode(&preview, &order, AccountMode::Live)
        .await?;
    let args = json!({"preview_id":preview.preview_id});
    let err = handle_paper_simulation(&db, &config, &scopes, &args)
        .await
        .err()
        .ok_or("live preview accepted")?;
    assert_eq!(err.code, ErrorCode::ApprovalPreviewMismatch);

    order.account_id = AccountId::from_static("U1234567");
    order.preview_id = OrderPreviewId::new();
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    db.append_order_preview(&preview, &order).await?;
    let args = json!({"preview_id":preview.preview_id});
    let err = handle_paper_simulation(&db, &config, &scopes, &args)
        .await
        .err()
        .ok_or("live account allowed")?;
    assert_eq!(err.code, ErrorCode::PaperTradingDisabled);
    Ok(())
}

#[tokio::test]
async fn simulation_requires_an_existing_unexpired_preview_without_overrides() -> TestResult {
    let (db, config, scopes, args) = fixture("DU1234567").await?;
    let id = OrderPreviewId::parse(arg_string(&args, "preview_id")?)?;
    let mut order = db
        .load_order_preview(&id)
        .await?
        .ok_or("missing preview")?
        .validated_order;
    order.preview_id = OrderPreviewId::new();
    order.expires_at = OffsetDateTime::now_utc() - time::Duration::minutes(1);
    let expired = create_order_preview(&order, AuditEventId::new(), None, None)?;
    db.append_order_preview(&expired, &order).await?;
    for invalid in [
        json!({"preview_id": id, "account_id":"DU9999999"}),
        json!({"preview_id": id, "approval_id":"override"}),
        json!({"preview_id": id, "idempotency_key":"override"}),
        json!({"preview_id": "bad-id"}),
        json!({"preview_id": OrderPreviewId::new()}),
        json!({"preview_id": expired.preview_id}),
    ] {
        assert!(
            handle_paper_simulation(&db, &config, &scopes, &invalid)
                .await
                .is_err()
        );
    }
    Ok(())
}
