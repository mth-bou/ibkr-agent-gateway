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
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"1234567893","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/1234567893"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"1234567893","order_status":"PendingCancel"})),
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
        let output = run_configured_cli(&config_path, secret, submit_args.clone()).await?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(value["broker_order_id"], "1234567893");
    }
    let cancel_args = |key: &str| {
        [
            "orders",
            "cancel",
            "--account",
            "DU1234567",
            "--broker-order-id",
            "1234567893",
            "--idempotency-key",
            key,
            "--enable-paper",
            "--paper-broker",
            "client-portal",
        ]
        .map(str::to_string)
        .to_vec()
    };
    let output = run_configured_cli(&config_path, secret, cancel_args("cli-real-cancel")).await?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout)?["status"],
        "pending_cancel"
    );
    assert_eq!(
        ibkr_agent_gateway::testing::orders::PaperOrderLifecycleStatus::from_cancel_receipt_status(
            None, true
        ),
        ibkr_agent_gateway::testing::orders::PaperOrderLifecycleStatus::PendingCancel
    );
    std::fs::write(&config_path, config(false, "DU1234567"))?;
    let disabled =
        run_configured_cli(&config_path, secret, cancel_args("cli-disabled-cancel")).await?;
    assert!(!disabled.status.success());
    assert!(String::from_utf8_lossy(&disabled.stderr).contains("PAPER_TRADING_DISABLED"));
    std::fs::write(&config_path, config(true, "DU9999999"))?;
    let denied = run_configured_cli(&config_path, secret, cancel_args("cli-other-cancel")).await?;
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("PAPER_TRADING_DISABLED"));
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 2);
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

#[tokio::test]
async fn early_cli_errors_are_audited_once_and_correlated_with_the_response()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::temp_dir().join(format!("ibkr-cli-audit-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory)?;
    let config = directory.join("config.yaml");
    let secret = "local-test-key-for-cli-audit-errors-0001";
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: fake\nauth:\n  enabled_scopes: [ibkr:orders:live:submit, ibkr:orders:paper:submit, ibkr:audit:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: IBKR_PAPER_CLI_TEST_SECRET\n",
            directory.join("audit.db").display()
        ),
    )?;
    let mut errors = Vec::new();
    for (args, code) in [
        (
            "approvals create --account DU1234567 --preview-id unused --live-submit",
            "LIVE_TRADING_DISABLED",
        ),
        (
            "orders submit --account DU1234567 --approval-id unused --idempotency-key example --enable-paper --paper-broker client-portal",
            "CONFIG_INVALID",
        ),
        ("accounts list", "AUTH_MISSING_SCOPE"),
    ] {
        let args = args.split_whitespace().map(str::to_owned).collect();
        let output = run_configured_cli(&config, secret, args).await?;
        assert!(!output.status.success());
        let error: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], code, "{error}");
        assert!(error["audit_event_id"].is_string(), "{error}");
        errors.push(error);
    }
    let tail = run_configured_cli(&config, secret, vec!["audit".into(), "tail".into()]).await?;
    assert!(tail.status.success());
    assert!(!String::from_utf8_lossy(&tail.stdout).contains("DU1234567"));
    let audit: serde_json::Value = serde_json::from_slice(&tail.stdout)?;
    let events = audit["events"].as_array().ok_or("missing events")?;
    assert_eq!(events.len(), errors.len());
    for (record, expected_type) in
        events
            .iter()
            .zip(["tool_denied_scope", "tool_failed", "tool_refused"])
    {
        assert_eq!(record["event"]["event_type"], expected_type);
    }
    for (record, error) in events.iter().zip(errors.iter().rev()) {
        assert_eq!(record["event"]["event_id"], error["audit_event_id"]);
        assert_eq!(record["event"]["error_code"], error["code"]);
    }
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

async fn run_configured_cli(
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

#[tokio::test]
async fn stdio_uses_the_selected_real_paper_writer_and_refuses_simulated_brackets()
-> Result<(), Box<dyn std::error::Error>> {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/1234567894"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"order_id":"1234567894","order_status":"Cancelled"}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let directory = std::env::temp_dir().join(format!("ibkr-stdio-paper-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory)?;
    let config = directory.join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: client_portal_gateway\n  base_url: {}/\nauth:\n  enabled_scopes: [ibkr:health:read, ibkr:orders:paper:cancel, ibkr:orders:paper:submit]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: IBKR_PAPER_CLI_TEST_SECRET\npaper_trading:\n  enabled: true\n  allowed_accounts: [DU1234567]\n",
            server.uri(),
            directory.join("audit.db").display()
        ),
    )?;
    let requests = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_paper_order_cancel","arguments":{"account_id":"DU1234567","broker_order_id":"1234567894","idempotency_key":"stdio-real-paper"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ibkr_paper_bracket_order_submit","arguments":{"account_id":"DU1234567","parent_approval_id":uuid::Uuid::new_v4().to_string(),"take_profit_approval_id":uuid::Uuid::new_v4().to_string(),"stop_loss_approval_id":uuid::Uuid::new_v4().to_string(),"idempotency_key":"no-simulated-group"}}}),
    ];
    let input = requests
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let output =
        tokio::task::spawn_blocking(move || -> Result<std::process::Output, std::io::Error> {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let mut child = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
                .args([
                    "--config",
                    config.to_str().unwrap_or_default(),
                    "mcp",
                    "serve",
                    "--transport",
                    "stdio",
                    "--paper-broker",
                    "client-portal",
                ])
                .env(
                    "IBKR_PAPER_CLI_TEST_SECRET",
                    "synthetic-paper-runtime-test-key-0001",
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(input.as_bytes())?;
            }
            child.wait_with_output()
        })
        .await??;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses = String::from_utf8(output.stdout)?
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let first: serde_json::Value = serde_json::from_str(
        responses[0]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("MCP text")?,
    )?;
    assert_eq!(first["broker_order_id"], "1234567894");
    assert_eq!(responses[1]["result"]["isError"], true);
    assert!(
        responses[1]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("MCP refusal")?
            .contains("BrokerCapabilityUnavailable")
    );
    assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 1);
    std::fs::remove_dir_all(directory)?;
    Ok(())
}
