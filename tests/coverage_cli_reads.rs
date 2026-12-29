//! Operator read and audit commands exercised through their real handlers.
#![cfg(feature = "unstable-internal-test-support")]
use ibkr_agent_gateway::{
    cli::{KillSwitchCommand, commands},
    testing::{
        audit::{AuditEventType, AuditHmacKey, AuditResultStatus, SqliteAuditWriter},
        auth::{PORTFOLIO_READ, POSITIONS_READ, ScopeSet},
        backend::{FakeBackend, FakeFixtureStore, IbkrBackend},
        domain::*,
        orders::create_order_preview,
    },
};
use std::sync::Arc;
use time::{Duration, OffsetDateTime};
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn fake() -> FakeBackend {
    FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"))
}
async fn writer() -> Result<SqliteAuditWriter, GatewayError> {
    SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await
}

#[tokio::test]
async fn human_and_json_read_commands_preserve_fixture_data_and_validate_identifiers() -> TestResult
{
    let backend = fake();
    let scopes = ScopeSet::read_only([PORTFOLIO_READ, POSITIONS_READ])?;
    for json in [false, true] {
        commands::accounts::list(&backend, json).await?;
        commands::backend::status(&backend, json).await?;
        commands::backend::requirements(&backend, json).await?;
        commands::account::summary(&backend, "DU1234567", json).await?;
        commands::portfolio::snapshot(&backend, "DU1234567", &scopes, json).await?;
        commands::positions::list(&backend, "DU1234567", json).await?;
        commands::orders::list(&backend, "DU1234567", json).await?;
        commands::orders::status(&backend, "DU1234567", "123", json).await?;
        commands::orders::executions(&backend, "DU1234567", json).await?;
        commands::market::snapshot(&backend, "265598", json).await?;
        commands::market::bars(&backend, "265598", "1 D", "5 mins", json).await?;
    }
    assert_eq!(
        commands::account::summary(&backend, " ", true)
            .await
            .err()
            .ok_or("blank account accepted")?
            .code,
        ErrorCode::InputMissingAccount
    );
    assert_eq!(
        commands::market::snapshot(&backend, "", true)
            .await
            .err()
            .ok_or("blank contract accepted")?
            .code,
        ErrorCode::InputInvalidContract
    );
    assert_eq!(
        commands::market::bars(&backend, "", "1 D", "5 mins", true)
            .await
            .err()
            .ok_or("blank bar contract accepted")?
            .code,
        ErrorCode::InputInvalidContract
    );
    Ok(())
}

#[tokio::test]
async fn account_human_output_handles_missing_currency_and_manual_session_requirements()
-> TestResult {
    let root = std::env::temp_dir().join(format!("ibkr-cli-reads-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let mut accounts = fake().list_accounts().await?;
    accounts[0].base_currency = None;
    std::fs::write(
        root.join("accounts_success.json"),
        serde_json::to_vec(&accounts)?,
    )?;
    let backend = FakeBackend::new(FakeFixtureStore::new(&root));
    commands::accounts::list(&backend, false).await?;
    for state in [
        BrokerSessionVisibility::ManualActionRequired,
        BrokerSessionVisibility::Unavailable,
    ] {
        let root2 = root.join(format!("session-{state:?}"));
        std::fs::create_dir(&root2)?;
        let status = BrokerSessionStatus {
            status: state,
            backend: BrokerBackendKind::Fake,
            checked_at: OffsetDateTime::now_utc(),
            last_keepalive_at: None,
            user_action: None,
            error_code: Some(ErrorCode::BrokerSessionRequired),
        };
        std::fs::write(
            root2.join("session_status_usable.json"),
            serde_json::to_vec(&status)?,
        )?;
        commands::backend::requirements(&FakeBackend::new(FakeFixtureStore::new(root2)), false)
            .await?;
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn operator_contract_filters_select_unique_candidates_and_report_missing_matches()
-> TestResult {
    use commands::contracts::{ContractFilters, parse_asset_class, parse_currency, parse_exchange};
    let backend = fake();
    let usd = parse_currency("usd")?;
    let eur = parse_currency("EUR")?;
    assert_eq!(parse_asset_class("ETF")?, AssetClass::Etf);
    assert!(parse_asset_class("FUT").is_err());
    assert!(parse_currency("US dollars").is_err());
    assert!(parse_exchange(" ").is_err());
    assert_eq!(parse_exchange(" smart ")?, "SMART");
    for json in [false, true] {
        commands::contracts::search(&backend, "AAPL", ContractFilters::default(), json).await?;
        commands::contracts::resolve(&backend, "AAPL", ContractFilters::default(), json).await?;
        commands::contracts::resolve(
            &backend,
            "AAPL",
            ContractFilters {
                asset_class: Some(AssetClass::Stock),
                currency: Some(&usd),
                exchange: Some("SMART"),
            },
            json,
        )
        .await?;
        commands::contracts::search(
            &backend,
            "AAPL",
            ContractFilters {
                asset_class: Some(AssetClass::Etf),
                ..Default::default()
            },
            json,
        )
        .await?;
    }
    assert_eq!(
        commands::contracts::resolve(
            &backend,
            "AAPL",
            ContractFilters {
                currency: Some(&eur),
                ..Default::default()
            },
            true
        )
        .await
        .err()
        .ok_or("unmatched currency resolved")?
        .code,
        ErrorCode::InputInvalidContract
    );
    assert_eq!(
        commands::contracts::resolve(&backend, "AMBIG", ContractFilters::default(), true)
            .await
            .err()
            .ok_or("ambiguity accepted")?
            .code,
        ErrorCode::InputAmbiguousContract
    );
    Ok(())
}

#[tokio::test]
async fn preview_parsing_and_approval_expiry_fail_before_creating_approval_records() -> TestResult {
    use commands::orders_preview::{PreviewRequest, preview};
    let audit = writer().await?;
    let backend = fake();
    let request =
        |side: &str, quantity: &str, limit_price: &str, currency: &str, enable_preview| {
            PreviewRequest {
                account: "DU1234567".into(),
                symbol: "AAPL".into(),
                side: side.into(),
                quantity: quantity.into(),
                order_type: "limit".into(),
                limit_price: Some(limit_price.into()),
                stop_price: None,
                trailing_amount: None,
                trailing_percent: None,
                currency: currency.into(),
                time_in_force: "day".into(),
                enable_preview,
            }
        };
    for args in [
        request("buy", "1", "100", "USD", false),
        request("buy", "NaN", "100", "USD", true),
        request("buy", "1", "NaN", "USD", true),
        request("buy", "1", "100", "US Dollars", true),
        request("hold", "1", "100", "USD", true),
        request("buy", "0", "100", "USD", true),
    ] {
        assert!(preview(&audit, &backend, &args, true).await.is_err());
    }
    preview(
        &audit,
        &backend,
        &request("sell", "1", "100", "USD", true),
        false,
    )
    .await?;
    let mut order: ValidatedOrder = serde_json::from_value(serde_json::json!({
        "validated_order_id":uuid::Uuid::new_v4(),"preview_id":uuid::Uuid::new_v4(),"intent_id":uuid::Uuid::new_v4(),"account_id":"DU1234567","contract_id":"265598","symbol":"AAPL","asset_class":"stock","side":"buy","quantity":{"value":"1"},"order_type":"limit","limit_price":{"amount":"100","currency":"USD"},"stop_price":null,"trailing_amount":null,"trailing_percent":null,"time_in_force":"day","expires_at":"2099-01-01T00:00:00Z","warnings":[]
    }))?;
    let preview_record = create_order_preview(&order, AuditEventId::new(), None, None)?;
    audit.append_order_preview(&preview_record, &order).await?;
    let id = order.preview_id.as_uuid().to_string();
    assert_eq!(
        commands::approvals::create(&audit, "DU7654321", &id, 60, true)
            .await
            .err()
            .ok_or("account mismatch accepted")?
            .code,
        ErrorCode::ApprovalPreviewMismatch
    );
    commands::approvals::create(&audit, "DU1234567", &id, 60, false).await?;
    order.expires_at = OffsetDateTime::now_utc() - Duration::seconds(5);
    order.preview_id = OrderPreviewId::new();
    order.validated_order_id = ValidatedOrderId::new();
    let mut expired = preview_record;
    expired.preview_id = order.preview_id.clone();
    expired.validated_order_id = order.validated_order_id.clone();
    expired.expires_at = order.expires_at;
    let id = order.preview_id.as_uuid().to_string();
    audit.append_order_preview(&expired, &order).await?;
    assert_eq!(
        commands::approvals::create(&audit, "DU1234567", &id, 60, true)
            .await
            .err()
            .ok_or("expired preview accepted")?
            .code,
        ErrorCode::PaperApprovalRequired
    );
    Ok(())
}

#[tokio::test]
async fn audit_read_export_and_verification_use_runtime_key_and_reject_external_key_ambiguity()
-> TestResult {
    let audit = writer().await?;
    let event = ibkr_agent_gateway::cli::audit::build_cli_audit_event(
        "ibkr_health",
        "ibkr:health:read",
        AuditEventType::ToolCompleted,
        AuditResultStatus::Completed,
    );
    audit.append(&event).await?;
    for json in [false, true] {
        commands::audit::tail(&audit, "", 10, json).await?;
        commands::audit::export(&audit, "", 10, json).await?;
        commands::audit::verify(&audit, "", "", json).await?;
    }
    let root = std::env::temp_dir().join(format!("ibkr-cli-audit-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let db = format!("sqlite://{}?mode=rwc", root.join("audit.sqlite3").display());
    let external = SqliteAuditWriter::connect(
        &db,
        Arc::new(AuditHmacKey::new(
            b"fixture-cli-audit-secret-0000000000000000000000000".to_vec(),
        )?),
    )
    .await?;
    external.append(&event).await?;
    commands::audit::tail(&audit, &db, 10, false).await?;
    commands::audit::tail(&audit, &db, 10, true).await?;
    commands::audit::export(&audit, &db, 10, false).await?;
    commands::audit::export(&audit, &db, 10, true).await?;
    assert_eq!(
        commands::audit::verify(&audit, &db, "", true)
            .await
            .err()
            .ok_or("missing external key accepted")?
            .code,
        ErrorCode::ConfigInvalid
    );
    assert_eq!(
        commands::audit::verify(
            &audit,
            &db,
            "IBKR_NONEXISTENT_COVERAGE_ENV_KEY_0000000",
            true
        )
        .await
        .err()
        .ok_or("missing env key accepted")?
        .code,
        ErrorCode::ConfigInvalid
    );
    let child_db = db.clone();
    let home = root.clone();
    let verified = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .args([
                "audit",
                "verify",
                "--database-url",
                &child_db,
                "--hmac-secret-env",
                "IBKR_COVERAGE_AUDIT_KEY",
                "--json",
            ])
            .env(
                "IBKR_COVERAGE_AUDIT_KEY",
                "fixture-cli-audit-secret-0000000000000000000000000",
            )
            .output()
    })
    .await??;
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    let pool = sqlx_sqlite::SqlitePool::connect(&db).await?;
    sqlx_core::query::query("UPDATE audit_events SET payload_json = '{}' WHERE event_id = ?1")
        .bind(event.event_id.as_uuid().to_string())
        .execute(&pool)
        .await?;
    assert_eq!(
        commands::audit::verify(&external, "", "", true)
            .await
            .err()
            .ok_or("tampered chain accepted")?
            .code,
        ErrorCode::AuditChainInvalid
    );
    pool.close().await;
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn operator_kill_switch_status_open_close_and_invalid_reasons_are_durable() -> TestResult {
    let audit = writer().await?;
    commands::kill_switch::run(&audit, &KillSwitchCommand::Status, false, true).await?;
    assert_eq!(
        commands::kill_switch::run(
            &audit,
            &KillSwitchCommand::Open {
                reason: "ready".to_string()
            },
            false,
            true
        )
        .await
        .err()
        .ok_or("disabled live opened")?
        .code,
        ErrorCode::LiveTradingDisabled
    );
    for reason in ["".to_string(), "x".repeat(513)] {
        assert_eq!(
            commands::kill_switch::run(&audit, &KillSwitchCommand::Close { reason }, true, true)
                .await
                .err()
                .ok_or("invalid reason accepted")?
                .code,
            ErrorCode::ConfigInvalid
        );
    }
    commands::kill_switch::run(
        &audit,
        &KillSwitchCommand::Open {
            reason: "fixture ready".to_string(),
        },
        true,
        false,
    )
    .await?;
    assert!(audit.live_kill_switch().await?.is_open());
    commands::kill_switch::run(
        &audit,
        &KillSwitchCommand::Close {
            reason: "fixture stop".to_string(),
        },
        true,
        false,
    )
    .await?;
    assert!(!audit.live_kill_switch().await?.is_open());
    Ok(())
}

#[test]
fn sidecar_operator_primitives_validate_identity_pairing_session_and_payload_binding() -> TestResult
{
    for json in [false, true] {
        commands::sidecar::identity_create(
            Some("fixture".to_string()),
            "public-fingerprint",
            json,
        )?;
        commands::sidecar::pairing_create("remote-1", "sidecar-fixture", "operator", -1, json)?;
        assert!(commands::sidecar::pairing_revoke("pairing-fixture", json).is_err());
        commands::sidecar::session_create("remote-1", "sidecar-fixture", 0, json)?;
        commands::sidecar::relay_accept(
            "remote-1",
            "sidecar-fixture",
            60,
            "ibkr_accounts_list",
            "ibkr:accounts:read",
            "{}",
            json,
        )?;
    }
    assert!(
        commands::sidecar::pairing_create("remote-1", "sidecar-fixture", " ", 60, true).is_err()
    );
    assert!(commands::sidecar::pairing_create("remote-1", " ", "operator", 60, true).is_err());
    assert!(commands::sidecar::pairing_revoke(" ", true).is_err());
    assert!(commands::sidecar::session_create("remote-1", " ", 60, true).is_err());
    assert!(
        commands::sidecar::relay_accept(
            "remote-1",
            "sidecar-fixture",
            60,
            "ibkr_accounts_list",
            "ibkr:accounts:read",
            "{broken",
            true
        )
        .is_err()
    );
    Ok(())
}
