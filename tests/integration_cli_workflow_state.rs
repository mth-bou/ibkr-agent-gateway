#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::approval::ApprovalService;
use ibkr_agent_gateway::testing::audit::{AuditHmacKey, SqliteAuditWriter};
use ibkr_agent_gateway::testing::domain::{
    AccountId, AssetClass, AuditEventId, ContractId, CurrencyCode, ErrorCode, LocalUserId, Money,
    OrderIntentId, OrderPreviewId, OrderSide, PreviewOrderType, Quantity, TimeInForce,
    ValidatedOrder, ValidatedOrderId,
};
use ibkr_agent_gateway::testing::orders::create_order_preview;
use rust_decimal::Decimal;
use std::sync::Arc;
use time::{Duration, OffsetDateTime};

#[tokio::test]
async fn missing_config_path_is_not_silently_replaced_by_fake_defaults()
-> Result<(), Box<dyn std::error::Error>> {
    let result = ibkr_agent_gateway::cli::run_from_args([
        "ibkr-agent",
        "--config",
        "/tmp/ibkr-agent-gateway-missing-config.yaml",
        "accounts",
        "list",
        "--json",
    ])
    .await;

    let Err(error) = result else {
        return Err("missing config path must fail".into());
    };
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    Ok(())
}

#[tokio::test]
async fn paper_submit_requires_persisted_approval_and_replays_idempotency()
-> Result<(), Box<dyn std::error::Error>> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect("sqlite::memory:", key).await?;
    let account = AccountId::from_static("DU1234567");
    let mut approval_service = ApprovalService::default();
    let order = validated_order(account.clone())?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    writer.append_order_preview(&preview, &order).await?;

    let approval = approval_service.create_approval(
        order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("local-user"),
        300,
    );
    writer.append_approval(&approval).await?;
    let approval_id = approval.approval_id.as_uuid().to_string();

    ibkr_agent_gateway::cli::commands::orders_paper::submit(
        &writer,
        account.as_str(),
        &approval_id,
        "integration-paper-idempotency-key",
        true,
        true,
    )
    .await?;

    ibkr_agent_gateway::cli::commands::orders_paper::submit(
        &writer,
        account.as_str(),
        &approval_id,
        "integration-paper-idempotency-key",
        true,
        true,
    )
    .await?;

    let consumed = ibkr_agent_gateway::cli::commands::orders_paper::submit(
        &writer,
        account.as_str(),
        &approval_id,
        "integration-paper-consumed-approval-key",
        true,
        true,
    )
    .await;
    let Err(consumed) = consumed else {
        return Err("consumed approval must refuse a fresh submit".into());
    };
    assert_eq!(consumed.code, ErrorCode::ApprovalConsumed);

    let conflict_order = validated_order(account.clone())?;
    let conflict_preview = create_order_preview(&conflict_order, AuditEventId::new(), None, None)?;
    writer
        .append_order_preview(&conflict_preview, &conflict_order)
        .await?;
    let conflicting_approval = approval_service.create_approval(
        conflict_order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("local-user"),
        300,
    );
    writer.append_approval(&conflicting_approval).await?;
    let conflict = ibkr_agent_gateway::cli::commands::orders_paper::submit(
        &writer,
        account.as_str(),
        &conflicting_approval.approval_id.as_uuid().to_string(),
        "integration-paper-idempotency-key",
        true,
        true,
    )
    .await;
    let Err(conflict) = conflict else {
        return Err("same idempotency key with different request must be refused".into());
    };
    assert_eq!(conflict.code, ErrorCode::PaperIdempotencyConflict);

    let missing = ibkr_agent_gateway::cli::commands::orders_paper::submit(
        &writer,
        account.as_str(),
        "019e35d0-aa66-7d33-a057-680d56300b57",
        "integration-paper-missing-approval-key",
        true,
        true,
    )
    .await;
    let Err(missing) = missing else {
        return Err("unknown approval id must be refused".into());
    };
    assert_eq!(missing.code, ErrorCode::PaperApprovalRequired);
    Ok(())
}

#[tokio::test]
async fn approval_create_requires_persisted_preview() -> Result<(), Box<dyn std::error::Error>> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect("sqlite::memory:", key).await?;
    let preview_id = OrderPreviewId::new().as_uuid().to_string();

    let result = ibkr_agent_gateway::cli::commands::approvals::create(
        &writer,
        "DU1234567",
        &preview_id,
        300,
        true,
    )
    .await;
    let Err(error) = result else {
        return Err("approval create must reject unknown preview ids".into());
    };
    assert_eq!(error.code, ErrorCode::PaperApprovalRequired);
    Ok(())
}

fn validated_order(account_id: AccountId) -> Result<ValidatedOrder, Box<dyn std::error::Error>> {
    let Some(currency) = CurrencyCode::new("USD") else {
        return Err("static currency rejected".into());
    };
    Ok(ValidatedOrder {
        validated_order_id: ValidatedOrderId::new(),
        preview_id: OrderPreviewId::new(),
        intent_id: OrderIntentId::new(),
        account_id,
        contract_id: ContractId::from_static("265598"),
        symbol: Some("AAPL".to_string()),
        asset_class: Some(AssetClass::Stock),
        side: OrderSide::Buy,
        quantity: Quantity::new(Decimal::ONE),
        order_type: PreviewOrderType::Limit,
        limit_price: Some(Money {
            amount: Decimal::new(100, 0),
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

#[tokio::test]
async fn cli_paper_client_portal_submit_cancel_and_replay_use_real_selected_writer()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!([{"order_id":"paper-real-receipt","order_status":"Submitted"}]),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/paper-real-receipt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"order_id":"paper-real-receipt","order_status":"PendingCancel"}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let directory = std::env::temp_dir().join(format!("ibkr-paper-cli-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory)?;
    let config_path = directory.join("config.yaml");
    let database = directory.join("audit.sqlite3");
    let secret = "paper-cli-fixture-secret-00000000000000000000000000000000";
    let sqlite_url = format!("sqlite://{}?mode=rwc", database.display());
    let writer = SqliteAuditWriter::connect(
        &sqlite_url,
        Arc::new(AuditHmacKey::new(secret.as_bytes().to_vec())?),
    )
    .await?;
    let account = AccountId::from_static("DU1234567");
    let order = validated_order(account.clone())?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    writer.append_order_preview(&preview, &order).await?;
    let approval = ApprovalService::default().create_approval(
        order.preview_id.clone(),
        account,
        LocalUserId::from_static("operator"),
        300,
    );
    writer.append_approval(&approval).await?;
    let config = |enabled: bool, allowlist: &str| {
        format!(
            "broker:\n  backend: client_portal_gateway\n  base_url: {}/\nauth:\n  enabled_scopes: [ibkr:orders:paper:submit, ibkr:orders:paper:cancel]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: IBKR_PAPER_CLI_TEST_SECRET\npaper_trading:\n  enabled: {}\n  allowed_accounts: [{}]\n",
            server.uri(),
            database.display(),
            enabled,
            allowlist
        )
    };
    std::fs::write(&config_path, config(true, "DU1234567"))?;
    let submit_args = vec![
        "orders".to_string(),
        "submit".to_string(),
        "--account".to_string(),
        "DU1234567".to_string(),
        "--approval-id".to_string(),
        approval.approval_id.as_uuid().to_string(),
        "--idempotency-key".to_string(),
        "cli-real-paper".to_string(),
        "--enable-paper".to_string(),
        "--paper-broker".to_string(),
        "client-portal".to_string(),
    ];
    for _ in 0..2 {
        let output = run_paper_cli(&config_path, secret, submit_args.clone()).await?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(value["broker_order_id"], "paper-real-receipt");
    }
    let cancel_args = |key: &str| {
        [
            "orders",
            "cancel",
            "--account",
            "DU1234567",
            "--broker-order-id",
            "paper-real-receipt",
            "--idempotency-key",
            key,
            "--enable-paper",
            "--paper-broker",
            "client-portal",
        ]
        .map(str::to_string)
        .to_vec()
    };
    let output = run_paper_cli(&config_path, secret, cancel_args("cli-real-cancel")).await?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&config_path, config(false, "DU1234567"))?;
    let disabled = run_paper_cli(&config_path, secret, cancel_args("cli-disabled-cancel")).await?;
    assert!(!disabled.status.success());
    assert!(String::from_utf8_lossy(&disabled.stderr).contains("PAPER_TRADING_DISABLED"));
    std::fs::write(&config_path, config(true, "DU9999999"))?;
    let denied = run_paper_cli(&config_path, secret, cancel_args("cli-other-cancel")).await?;
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("PAPER_TRADING_DISABLED"));
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 2);
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

async fn run_paper_cli(
    config: &std::path::Path,
    secret: &str,
    args: Vec<String>,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let config = config.to_path_buf();
    let secret = secret.to_string();
    Ok(tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .arg("--config")
            .arg(config)
            .arg("--json")
            .args(args)
            .env("IBKR_PAPER_CLI_TEST_SECRET", secret)
            .output()
    })
    .await??)
}
