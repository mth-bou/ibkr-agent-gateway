#![cfg(feature = "unstable-internal-test-support")]

//! Actual CLI/stdio processes with a stateful mock CPAPI; no IBKR qualification.

use ibkr_agent_gateway::testing::audit::{AuditHmacKey, SqliteAuditWriter};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Output, Stdio},
    sync::{Arc, Mutex},
};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{Duration, timeout},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const ACCOUNT: &str = "DU1234567";
const SECRET: &str = "synthetic-r055-key-for-isolated-process-tests";
const PREVIEW: &[&str] = &[
    "orders",
    "preview",
    "--account",
    ACCOUNT,
    "--symbol",
    "AAPL",
    "--side",
    "buy",
    "--quantity",
    "10",
    "--limit-price",
    "100",
    "--enable-preview",
];

struct Harness {
    directory: PathBuf,
    config: PathBuf,
    server: MockServer,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

impl Harness {
    async fn new() -> TestResult<Self> {
        let server = MockServer::start().await;
        let directory = std::env::temp_dir().join(format!("ibkr-r055-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory)?;
        let config = directory.join("config.yaml");
        std::fs::write(
            &config,
            format!(
                "broker:\n  backend: client_portal_gateway\n  base_url: {}/\nauth:\n  enabled_scopes: [ibkr:audit:read, ibkr:health:read, ibkr:accounts:read, ibkr:positions:read, ibkr:marketdata:read, ibkr:orders:read, ibkr:orders:preview, ibkr:approvals:create, ibkr:orders:paper:submit, ibkr:orders:paper:modify, ibkr:orders:paper:cancel]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: IBKR_R055_TEST_HMAC\npaper_trading:\n  enabled: true\n  allowed_accounts: [DU1234567]\n",
                server.uri(),
                directory.join("audit.db").display()
            ),
        )?;
        Mock::given(method("GET"))
            .and(path("/iserver/secdef/search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"conid":"265598", "symbol":"AAPL", "secType":"STK"}])),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path("/iserver/contract/265598/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"con_id":265598, "symbol":"AAPL", "instrument_type":"STK", "currency":"USD", "exchange":"SMART"}))).mount(&server).await;
        Mock::given(method("GET"))
            .and(path("/iserver/accounts"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"accounts":[ACCOUNT], "selectedAccount":ACCOUNT})),
            )
            .mount(&server)
            .await;
        Ok(Self {
            directory,
            config,
            server,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        cmd.arg("--config")
            .arg(&self.config)
            .env("IBKR_R055_TEST_HMAC", SECRET)
            .kill_on_drop(true);
        cmd
    }

    async fn cli(&self, args: &[&str]) -> TestResult<Output> {
        Ok(timeout(
            Duration::from_secs(10),
            self.command().arg("--json").args(args).output(),
        )
        .await??)
    }

    async fn value(&self, args: &[&str]) -> TestResult<Value> {
        let output = self.cli(args).await?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    async fn expect_account_discovery(&self) {
        Mock::given(method("GET"))
            .and(path("/portfolio/accounts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "id": ACCOUNT, "accountId": ACCOUNT, "accountType": "INDIVIDUAL", "currency": "USD"
            }])))
            .up_to_n_times(1)
            .expect(1)
            .mount(&self.server)
            .await;
    }

    async fn approval(&self) -> TestResult<String> {
        self.expect_account_discovery().await;
        let before = self
            .server
            .received_requests()
            .await
            .ok_or("requests")?
            .len();
        let preview = self.value(PREVIEW).await?;
        assert_eq!(preview["account_mode"], "paper");
        let requests = self.server.received_requests().await.ok_or("requests")?;
        assert_eq!(
            requests[before..]
                .iter()
                .map(|request| request.url.path())
                .collect::<Vec<_>>(),
            [
                "/portfolio/accounts",
                "/iserver/secdef/search",
                "/iserver/contract/265598/info"
            ]
        );
        let id = preview["preview_id"].as_str().ok_or("preview id")?;
        let approval = self
            .value(&[
                "approvals",
                "create",
                "--account",
                ACCOUNT,
                "--preview-id",
                id,
            ])
            .await?;
        Ok(approval["approval_id"]
            .as_str()
            .ok_or("approval id")?
            .to_string())
    }

    async fn submit(&self, approval: &str, key: &str) -> TestResult<Output> {
        self.cli(&[
            "orders",
            "submit",
            "--account",
            ACCOUNT,
            "--approval-id",
            approval,
            "--idempotency-key",
            key,
            "--enable-paper",
            "--paper-broker",
            "client-portal",
        ])
        .await
    }

    async fn modify(&self, key: &str, quantity: &str) -> TestResult<Value> {
        let mut child = self
            .command()
            .args([
                "mcp",
                "serve",
                "--transport",
                "stdio",
                "--paper-broker",
                "client-portal",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let requests = [
            json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":"2025-11-25", "capabilities":{}, "clientInfo":{"name":"r055-local-test", "version":"1"}}}),
            json!({"jsonrpc":"2.0", "method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{"name":"ibkr_paper_order_modify", "arguments":{"account_id":ACCOUNT, "broker_order_id":"123456", "idempotency_key":key, "quantity":quantity}}}),
        ];
        let mut stdin = child.stdin.take().ok_or("stdin")?;
        for request in requests {
            stdin.write_all(format!("{request}\n").as_bytes()).await?;
        }
        drop(stdin);
        let output = timeout(Duration::from_secs(10), child.wait_with_output()).await??;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let responses = String::from_utf8(output.stdout)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(responses
            .into_iter()
            .find(|response| response["id"] == 2)
            .ok_or("modify response")?)
    }

    async fn audit(&self) -> TestResult<SqliteAuditWriter> {
        Ok(SqliteAuditWriter::connect(
            &format!(
                "sqlite://{}?mode=rwc",
                self.directory.join("audit.db").display()
            ),
            Arc::new(AuditHmacKey::new(SECRET.as_bytes().to_vec())?),
        )
        .await?)
    }
}

#[tokio::test]
async fn processes_exercise_reads_preview_approval_paper_lifecycle_and_restart_replay() -> TestResult
{
    let harness = Harness::new().await?;
    Mock::given(method("POST"))
        .and(path("/iserver/auth/status"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"authenticated":true,"connected":true,"competing":false})),
        )
        .expect(1)
        .mount(&harness.server)
        .await;
    harness.expect_account_discovery().await;
    let state = Arc::new(Mutex::new(("Submitted", 10_u64)));
    let read_state = state.clone();
    Mock::given(method("GET")).and(path("/iserver/account/orders"))
        .respond_with(move |_: &wiremock::Request| {
            let (status, quantity) = *read_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            ResponseTemplate::new(200).set_body_json(json!({"snapshot":true, "orders":[{"acct":ACCOUNT,"orderId":123456,"order_ref":"paper-cycle", "status":status,"side":"BUY", "totalSize":quantity,"filledQuantity":0,"conid":265598,"cashCcy":"USD"}]}))
        }).expect(2).mount(&harness.server).await;
    Mock::given(method("POST")).and(path("/iserver/account/DU1234567/orders"))
        .and(wiremock::matchers::body_json(json!({"orders":[{"acctId":ACCOUNT,"cOID":"paper-cycle","conid":265598,"orderType":"LMT","side":"BUY","tif":"DAY","quantity":10,"price":100}]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"order_id":"123456","order_status":"Submitted"}]))).expect(1).mount(&harness.server).await;
    let modify_state = state.clone();
    Mock::given(method("POST")).and(path("/iserver/account/DU1234567/order/123456"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            let quantity = body["quantity"].as_u64().unwrap_or_default();
            if body != json!({"acctId":ACCOUNT,"cOID":"paper-cycle","conid":265598,"orderType":"LMT","side":"BUY","tif":"DAY","quantity":quantity,"price":100}) || ![8, 6].contains(&quantity) { return ResponseTemplate::new(400); }
            *modify_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ("Submitted", quantity);
            ResponseTemplate::new(200).set_body_json(json!([{"order_id":"123456","order_status":"Submitted"}]))
        }).expect(2).mount(&harness.server).await;
    let cancel_state = state.clone();
    Mock::given(method("DELETE"))
        .and(path("/iserver/account/DU1234567/order/123456"))
        .respond_with(move |_: &wiremock::Request| {
            cancel_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0 = "Cancelled";
            ResponseTemplate::new(200)
                .set_body_json(json!({"order_id":"123456","order_status":"Cancelled"}))
        })
        .expect(1)
        .mount(&harness.server)
        .await;

    assert_eq!(
        harness.value(&["backend", "status"]).await?["status"],
        "usable"
    );
    let accounts = harness.value(&["accounts", "list"]).await?;
    assert_eq!(accounts.as_array().ok_or("accounts")?.len(), 1);
    let approval = harness.approval().await?;
    let first = harness.submit(&approval, "paper-cycle").await?;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let replay = harness.submit(&approval, "paper-cycle").await?;
    assert!(replay.status.success());
    assert_eq!(first.stdout, replay.stdout);
    let status = harness
        .value(&[
            "orders",
            "status",
            "--account",
            ACCOUNT,
            "--broker-order-id",
            "123456",
        ])
        .await?;
    assert_eq!(status["status"], "open");
    let modify = harness.modify("paper-modify-1", "8").await?;
    assert_ne!(modify["result"]["isError"], true, "{modify}");
    assert_eq!(modify, harness.modify("paper-modify-1", "8").await?);
    let conflict = harness.modify("paper-modify-1", "7").await?;
    assert_eq!(conflict["result"]["isError"], true);
    assert_ne!(
        harness.modify("paper-modify-2", "6").await?["result"]["isError"],
        true
    );
    assert_eq!(
        *state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        ("Submitted", 6)
    );
    let cancel = [
        "orders",
        "cancel",
        "--account",
        ACCOUNT,
        "--broker-order-id",
        "123456",
        "--idempotency-key",
        "paper-cancel",
        "--enable-paper",
        "--paper-broker",
        "client-portal",
    ];
    assert_eq!(harness.value(&cancel).await?, harness.value(&cancel).await?);
    assert_eq!(
        harness
            .value(&[
                "orders",
                "status",
                "--account",
                ACCOUNT,
                "--broker-order-id",
                "123456"
            ])
            .await?["status"],
        "cancelled"
    );
    assert_eq!(
        harness.modify("after-cancel", "5").await?["result"]["isError"],
        true
    );
    let audit = harness.audit().await?;
    assert!(audit.pending_order_idempotency_records().await?.is_empty());
    let verify = harness.value(&["audit", "verify"]).await?;
    assert_eq!(verify["chain_valid"], true);
    Ok(())
}

#[tokio::test]
async fn lost_submit_reply_is_recovered_by_original_client_id_after_restart() -> TestResult {
    let harness = Harness::new().await?;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&harness.server)
        .await;
    Mock::given(method("GET")).and(path("/iserver/account/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"snapshot":true,"orders":[{"acct":ACCOUNT,"orderId":123456,"order_ref":"uncertain-submit","status":"Submitted"}]}))).expect(1).mount(&harness.server).await;
    let approval = harness.approval().await?;
    assert!(
        !harness
            .submit(&approval, "uncertain-submit")
            .await?
            .status
            .success()
    );
    assert_eq!(
        harness
            .audit()
            .await?
            .pending_order_idempotency_records()
            .await?
            .len(),
        1
    );
    let recovered = harness.submit(&approval, "uncertain-submit").await?;
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&recovered.stdout)?["broker_order_id"],
        "123456"
    );
    assert!(
        harness
            .audit()
            .await?
            .pending_order_idempotency_records()
            .await?
            .is_empty()
    );
    assert_eq!(
        harness.modify("unknown-recovered-ticket", "8").await?["result"]["isError"],
        true
    );
    Ok(())
}

#[tokio::test]
async fn unavailable_broker_does_not_release_approval_or_resend_after_restart() -> TestResult {
    let harness = Harness::new().await?;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&harness.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/iserver/account/orders"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&harness.server)
        .await;
    let approval = harness.approval().await?;
    assert!(
        !harness
            .submit(&approval, "unknown-submit")
            .await?
            .status
            .success()
    );
    assert!(
        !harness
            .submit(&approval, "unknown-submit")
            .await?
            .status
            .success()
    );
    assert!(
        !harness
            .submit(&approval, "fresh-key-cannot-bypass")
            .await?
            .status
            .success()
    );
    assert_eq!(
        harness
            .audit()
            .await?
            .pending_order_idempotency_records()
            .await?
            .len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn uncertain_modify_reply_stays_blocked_after_stdio_process_restart() -> TestResult {
    let harness = Harness::new().await?;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"order_id":"123456","order_status":"Submitted"}])),
        )
        .expect(1)
        .mount(&harness.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/order/123456"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&harness.server)
        .await;
    let approval = harness.approval().await?;
    assert!(
        harness
            .submit(&approval, "modify-uncertainty-submit")
            .await?
            .status
            .success()
    );
    assert_eq!(
        harness.modify("uncertain-modify", "8").await?["result"]["isError"],
        true
    );
    assert_eq!(
        harness.modify("uncertain-modify", "8").await?["result"]["isError"],
        true
    );
    assert_eq!(
        harness.modify("fresh-modify-key", "6").await?["result"]["isError"],
        true
    );
    use sqlx_core::row::Row;
    let pool = sqlx_sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!(
            "sqlite://{}",
            harness.directory.join("audit.db").display()
        ))
        .await?;
    let row = sqlx_core::query::query(
        "SELECT status FROM order_idempotency_records WHERE idempotency_key = 'uncertain-modify'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(row.try_get::<String, _>("status")?, "failed_after_writer");
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn broker_login_expiry_and_selected_account_mismatch_refuse_reads() -> TestResult {
    let harness = Harness::new().await?;
    Mock::given(method("GET"))
        .and(path("/portfolio/accounts"))
        .respond_with(ResponseTemplate::new(401))
        .expect(2)
        .mount(&harness.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/iserver/accounts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"accounts":["DU9999999"],"selectedAccount":"DU9999999"})),
        )
        .with_priority(1)
        .expect(1)
        .mount(&harness.server)
        .await;
    for args in [&["accounts", "list"][..], PREVIEW] {
        let expired = harness.cli(args).await?;
        assert!(!expired.status.success());
        assert!(String::from_utf8_lossy(&expired.stderr).contains("BROKER_SESSION_REQUIRED"));
    }
    let mismatch = harness
        .cli(&[
            "orders",
            "status",
            "--account",
            ACCOUNT,
            "--broker-order-id",
            "123456",
        ])
        .await?;
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("BROKER_CAPABILITY_UNAVAILABLE"));
    let requests = harness.server.received_requests().await.ok_or("requests")?;
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| request.method == "GET"));
    Ok(())
}

#[tokio::test]
async fn terminated_submit_process_is_recovered_without_sending_another_order() -> TestResult {
    let harness = Harness::new().await?;
    let received = Arc::new(tokio::sync::Notify::new());
    let signal = received.clone();
    Mock::given(method("POST"))
        .and(path("/iserver/account/DU1234567/orders"))
        .respond_with(move |_: &wiremock::Request| {
            signal.notify_one();
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(3))
                .set_body_json(json!([{"order_id":"123456","order_status":"Submitted"}]))
        })
        .expect(1)
        .mount(&harness.server)
        .await;
    Mock::given(method("GET")).and(path("/iserver/account/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"snapshot":true,"orders":[{"acct":ACCOUNT,"orderId":123456,"order_ref":"terminated-submit","status":"Submitted"}]}))).expect(1).mount(&harness.server).await;
    let approval = harness.approval().await?;
    let mut child = harness
        .command()
        .args([
            "--json",
            "orders",
            "submit",
            "--account",
            ACCOUNT,
            "--approval-id",
            &approval,
            "--idempotency-key",
            "terminated-submit",
            "--enable-paper",
            "--paper-broker",
            "client-portal",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    timeout(Duration::from_secs(5), received.notified()).await?;
    let audit = harness.audit().await?;
    assert_eq!(audit.pending_order_idempotency_records().await?.len(), 1);
    child.kill().await?;
    assert_eq!(audit.pending_order_idempotency_records().await?.len(), 1);
    let replay = harness.submit(&approval, "terminated-submit").await?;
    assert!(
        replay.status.success(),
        "{}",
        String::from_utf8_lossy(&replay.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&replay.stdout)?["broker_order_id"],
        "123456"
    );
    assert!(audit.pending_order_idempotency_records().await?.is_empty());
    assert!(
        !harness
            .submit(&approval, "new-key-after-recovered-submit")
            .await?
            .status
            .success()
    );
    Ok(())
}
