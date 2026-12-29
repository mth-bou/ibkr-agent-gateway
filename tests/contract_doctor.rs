//! Exercises doctor and local profile boundaries through the CLI and stdio MCP.

use rmcp::{ServiceExt, model::CallToolRequestParams, transport::TokioChildProcess};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use tokio::process::Command;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const CONFIG: &[&str] = &["--config", "config.json"];

struct Home(PathBuf);

impl Home {
    fn new() -> TestResult<Self> {
        let directory =
            std::env::temp_dir().join(format!("private-doctor-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory)?;
        Ok(Self(directory))
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        command.current_dir(&self.0);
        for key in ["HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"] {
            command.env(key, &self.0);
        }
        command.env(
            "TEST_DOCTOR_KEY",
            "private-doctor-audit-key-at-least-32-bytes",
        );
        command
    }

    fn configure_cpapi(&self, server: &MockServer, scopes: &[&str]) -> std::io::Result<()> {
        fs::write(
            self.0.join("config.json"),
            config(cpapi(server), scopes).to_string(),
        )
    }

    fn stdio_command(&self) -> Command {
        let mut command = self.command();
        command
            .args(CONFIG)
            .args(["mcp", "serve", "--transport", "stdio"]);
        command
    }

    async fn check(&self, flags: &[&str], expected_error: Option<&str>) -> TestResult<Value> {
        let output = self
            .command()
            .args(flags)
            .args(["doctor", "--json"])
            .output()
            .await?;
        for bytes in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains("private-") && !text.contains("DU1234567"));
        }
        if let Some(code) = expected_error {
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(error["code"], code, "{error}");
            assert!(error["audit_event_id"].is_string());
            Ok(error)
        } else {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let report: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(report["status"], "ok");
            Ok(report)
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn config(broker: Value, scopes: &[&str]) -> Value {
    json!({
        "broker": broker,
        "auth": {"enabled_scopes": scopes},
        "audit": {"sqlite_path": "private-state.db", "hmac_secret_env": "TEST_DOCTOR_KEY"},
    })
}

fn cpapi(server: &MockServer) -> Value {
    json!({
        "backend": "client_portal_gateway",
        "base_url": format!("{}/v1/api/", server.uri()),
    })
}

async fn request_count(server: &MockServer) -> TestResult<usize> {
    Ok(server
        .received_requests()
        .await
        .ok_or("no recording")?
        .len())
}

#[tokio::test]
async fn portfolio_only_profile_does_not_fetch_positions_over_cli_or_mcp() -> TestResult {
    let server = MockServer::start().await;
    let home = Home::new()?;
    home.configure_cpapi(&server, &["ibkr:health:read", "ibkr:portfolio:read"])?;
    let summary = json!({"netliquidation":{"amount":123, "currency":"USD"}});
    Mock::given(method("GET"))
        .and(path("/v1/api/portfolio/DU1234567/summary"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&summary))
        .expect(2)
        .mount(&server)
        .await;
    let output = home
        .command()
        .args(CONFIG)
        .args(["portfolio", "snapshot", "--account", "DU1234567", "--json"])
        .output()
        .await?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshot: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        snapshot,
        json!({"account_id":"DU1234567","summary":summary,"positions_included":false})
    );
    let client = ().serve(TokioChildProcess::new(home.stdio_command())?).await?;
    let response = client
        .call_tool(
            CallToolRequestParams::new("ibkr_portfolio_snapshot")
                .with_arguments(serde_json::from_value(json!({"account_id":"DU1234567"}))?),
        )
        .await?;
    let data = response.structured_content.ok_or("missing snapshot")?;
    assert_eq!(data["data"], snapshot);
    client.cancel().await?;
    assert_eq!(request_count(&server).await?, 2);
    Ok(())
}

#[tokio::test]
async fn research_previews_live_accounts_without_granting_write_access() -> TestResult {
    check_research_previews(Some("live"), false, true).await?;
    check_research_previews(None, true, true).await
}

#[tokio::test]
async fn research_refuses_undeclared_or_conflicting_modes_without_leaking_accounts() -> TestResult {
    check_research_previews(None, false, false).await?;
    check_research_previews(Some("paper"), true, false).await
}

async fn check_research_previews(
    mode: Option<&str>,
    declared_live: bool,
    accepted: bool,
) -> TestResult {
    const ACCOUNT: &str = "U1234567";
    const ACCOUNTS: &str = "/v1/api/portfolio/accounts";
    const SEARCH: &str = "/v1/api/iserver/secdef/search";
    const INFO: &str = "/v1/api/iserver/contract/265598/info";
    let server = MockServer::start().await;
    let home = Home::new()?;
    let mut profile = config(cpapi(&server), &[]);
    profile["auth"] = json!({"profile":"research"});
    if declared_live {
        profile["live_trading"] = json!({"enabled":false,"allowed_accounts":[ACCOUNT]});
    }
    fs::write(home.0.join("config.json"), profile.to_string())?;
    let mut account = json!({"accountId":ACCOUNT,"currency":"USD"});
    if let Some(mode) = mode {
        account["account_mode"] = json!(mode);
    }
    for (endpoint, body) in [
        (ACCOUNTS, json!([account])),
        (
            SEARCH,
            json!([{"conid":"265598","symbol":"AAPL","secType":"STK"}]),
        ),
        (
            INFO,
            json!({"con_id":265598,"symbol":"AAPL","instrument_type":"STK","currency":"USD","exchange":"SMART"}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }

    let output = home
        .command()
        .args(CONFIG)
        .args(["orders", "preview", "--account", ACCOUNT])
        .args(["--symbol", "AAPL", "--side", "buy", "--quantity", "1"])
        .args(["--limit-price", "100", "--enable-preview", "--json"])
        .output()
        .await?;
    assert_eq!(
        output.status.success(),
        accepted,
        "mode={mode:?}, declared_live={declared_live}"
    );
    if accepted {
        let preview: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(preview["account_mode"], "live");
    } else {
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains(ACCOUNT));
        let error: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], "ORDER_POLICY_REFUSED");
    }

    let client = ().serve(TokioChildProcess::new(home.stdio_command())?).await?;
    let tools = client.list_all_tools().await?;
    assert!(!tools.iter().any(|tool| {
        ["_submit", "_modify", "_cancel"]
            .into_iter()
            .any(|suffix| tool.name.ends_with(suffix))
    }));
    for (name, args) in [
        (
            "ibkr_order_preview",
            json!({
                "account_id":ACCOUNT,"symbol":"AAPL","side":"buy","quantity":"1",
                "order_type":"limit","limit_price":"100","time_in_force":"day"
            }),
        ),
        (
            "ibkr_bracket_order_preview",
            json!({
                "account_id":ACCOUNT,"symbol":"AAPL","side":"buy","quantity":"1",
                "entry_limit_price":"100","take_profit_limit_price":"110","stop_loss_stop_price":"90"
            }),
        ),
    ] {
        let response = client
            .call_tool(
                CallToolRequestParams::new(name).with_arguments(serde_json::from_value(args)?),
            )
            .await?;
        assert_eq!(response.is_error, Some(!accepted), "{name}");
        if accepted {
            let preview = response.structured_content.ok_or("missing preview")?;
            assert_eq!(preview["data"]["account_mode"], "live", "{name}");
        } else {
            let error = serde_json::to_value(response)?;
            assert!(!error.to_string().contains(ACCOUNT));
            assert_eq!(error["_meta"]["code"], "ORDER_POLICY_REFUSED", "{name}");
        }
    }
    client.cancel().await?;
    // Exactly one account lookup per preview, including the three-leg bracket.
    let requests = server.received_requests().await.ok_or("missing requests")?;
    let expected: &[&str] = if accepted {
        &[ACCOUNTS, SEARCH, INFO]
    } else {
        &[ACCOUNTS]
    };
    assert!(requests.iter().all(|r| r.method.as_str() == "GET"));
    assert_eq!(
        requests.iter().map(|r| r.url.path()).collect::<Vec<_>>(),
        expected.repeat(3)
    );
    Ok(())
}

#[tokio::test]
async fn demo_reports_only_visible_stdio_tools_and_never_claims_remote_readiness() -> TestResult {
    let home = Home::new()?;
    let report = home.check(&[], None).await?;
    assert_eq!(report["mode"], "demo");
    assert_eq!(report["backend"], "fake");
    assert_eq!(report["audit_chain"], "valid");
    assert_eq!(report["session"], "usable");
    assert_eq!(report["accounts"], "available");
    assert_eq!(report["stdio_oauth"], "not_required");
    assert_eq!(report["remote_oauth"], "disabled");
    assert_eq!(report["remote_deployment"], "not_tested");
    let described = home
        .command()
        .args([
            "mcp",
            "serve",
            "--transport",
            "stdio",
            "--describe",
            "--json",
        ])
        .output()
        .await?;
    let mcp: Value = serde_json::from_slice(&described.stdout)?;
    assert_eq!(
        report["stdio_tools"],
        mcp["tools"].as_array().ok_or("missing tools")?.len()
    );
    let text = home.command().arg("doctor").output().await?;
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout)?;
    assert!(text.contains("Offline demo") && !text.contains("DU1234567"));
    Ok(())
}

#[tokio::test]
async fn installed_profile_checks_the_audit_chain_without_disclosing_records() -> TestResult {
    use sqlx_core::query::query;
    use sqlx_sqlite::SqlitePool;
    let home = Home::new()?;
    let directory = home.0.join(".ibkr-agent");
    fs::create_dir(&directory)?;
    let mut profile = config(json!({"backend":"fake"}), &["ibkr:health:read"]);
    profile["safety"] = json!({"remote_mcp_enabled":true});
    profile["remote_mcp"] = json!({
        "enabled":true, "bind_address":"127.0.0.1:8080",
        "resource":"https://private-gateway.example.invalid/mcp",
        "issuer":"https://private-auth.example.invalid/",
        "jwks_url":"https://private-auth.example.invalid/jwks",
        "audiences":["https://private-gateway.example.invalid/mcp"],
        "allowed_scopes":["ibkr:health:read"], "token_id_hmac_secret_env":"TEST_DOCTOR_KEY"
    });
    fs::write(directory.join("gateway.json"), profile.to_string())?;
    let report = home.check(&[], None).await?;
    assert_eq!(report["accounts"], "skipped_missing_scope");
    assert_eq!(report["remote_oauth"], "configured");
    assert_eq!(report["remote_deployment"], "not_tested");
    let db = SqlitePool::connect(&format!(
        "sqlite://{}",
        home.0.join("private-state.db").display()
    ))
    .await?;
    let changed = query(
        "UPDATE audit_events SET payload_json = '{}' WHERE payload_json LIKE '%ibkr_doctor%'",
    )
    .execute(&db)
    .await?;
    assert_eq!(changed.rows_affected(), 1);
    db.close().await;
    home.check(&[], Some("AUDIT_CHAIN_INVALID")).await?;
    Ok(())
}

#[tokio::test]
async fn doctor_respects_local_scopes_and_only_probes_session_and_permitted_accounts() -> TestResult
{
    let home = Home::new()?;
    let server = MockServer::start().await;
    home.configure_cpapi(&server, &["ibkr:accounts:read"])?;
    home.check(CONFIG, Some("AUTH_MISSING_SCOPE")).await?;
    assert_eq!(request_count(&server).await?, 0);

    Mock::given(method("POST"))
        .and(path("/v1/api/iserver/auth/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"authenticated":true})))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/api/portfolio/accounts"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!([{"accountId":"DU1234567", "accountAlias":"private-account"}]),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    home.configure_cpapi(&server, &["ibkr:health:read"])?;
    let report = home.check(CONFIG, None).await?;
    assert_eq!(report["accounts"], "skipped_missing_scope");
    home.configure_cpapi(&server, &["ibkr:health:read", "ibkr:accounts:read"])?;
    let report = home.check(CONFIG, None).await?;
    assert_eq!(report["mode"], "broker");
    assert_eq!(report["backend"], "client_portal_gateway");
    assert_eq!(report["accounts"], "available");
    assert_eq!(request_count(&server).await?, 3);
    Ok(())
}

#[tokio::test]
async fn failed_session_or_empty_accounts_produce_only_a_safe_actionable_error() -> TestResult {
    let home = Home::new()?;
    let server = MockServer::start().await;
    home.configure_cpapi(&server, &["ibkr:health:read", "ibkr:accounts:read"])?;
    for (status, authenticated, code, hint) in [
        (503, false, "BROKER_BACKEND_UNAVAILABLE", "TLS"),
        (200, false, "BROKER_SESSION_REQUIRED", "login"),
        (200, true, "INPUT_MISSING_ACCOUNT", "permissions"),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/v1/api/iserver/auth/status"))
            .respond_with(ResponseTemplate::new(status).set_body_json(
                json!({"authenticated":authenticated,"message":"private-broker-message"}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/api/portfolio/accounts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        let error = home.check(CONFIG, Some(code)).await?;
        assert!(
            error["user_action"]
                .as_str()
                .is_some_and(|action| action.contains(hint))
        );
        assert_eq!(
            request_count(&server).await?,
            if authenticated { 2 } else { 1 }
        );
    }
    Ok(())
}

#[tokio::test]
async fn mcp_inspection_and_invalid_startup_never_recover_pending_orders() -> TestResult {
    use sqlx_core::query::query;
    use sqlx_sqlite::SqlitePool;
    let home = Home::new()?;
    let server = MockServer::start().await;
    home.configure_cpapi(&server, &["ibkr:health:read"])?;
    let inspect = [
        "mcp",
        "serve",
        "--transport",
        "stdio",
        "--describe",
        "--json",
    ];
    let command = || {
        let mut cmd = home.command();
        cmd.args(CONFIG).stdin(std::process::Stdio::null());
        cmd
    };
    assert!(command().args(inspect).output().await?.status.success());
    let db = SqlitePool::connect(&format!(
        "sqlite://{}",
        home.0.join("private-state.db").display()
    ))
    .await?;
    query("INSERT INTO order_idempotency_records (idempotency_key, request_hash, created_at, payload_json, status, updated_at) VALUES ('pending-demo', 'hash', 1, ?1, 'pending_writer', 1)")
        .bind(json!({"workflow":"paper","operation":"submit","account_id":"DU1234567"}).to_string())
        .execute(&db).await?;
    db.close().await;
    assert!(command().args(inspect).output().await?.status.success());
    assert_eq!(request_count(&server).await?, 0);
    for args in [
        &["mcp", "serve", "--transport", "http"][..],
        &[
            "mcp",
            "serve",
            "--transport",
            "stdio",
            "--enable-paper-simulation",
        ],
    ] {
        assert!(!command().args(args).output().await?.status.success());
        assert_eq!(request_count(&server).await?, 0);
    }
    let started = command()
        .args(["mcp", "serve", "--transport", "stdio"])
        .output()
        .await?;
    assert!(started.status.success());
    assert!(request_count(&server).await? > 0);
    Ok(())
}
