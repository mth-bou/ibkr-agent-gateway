//! An independent MCP implementation exercises the real stdio process.
//! This is local protocol evidence, not an external provider qualification.
use rmcp::{ServiceExt, model::CallToolRequestParams, transport::TokioChildProcess};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::process::Command;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn official_sdk_negotiates_discovers_validates_calls_and_observes_scope_denial() -> TestResult
{
    tokio::time::timeout(Duration::from_secs(30), async {
        let fixture = Fixture(std::env::temp_dir().join(format!("ibkr-rmcp-{}", uuid::Uuid::new_v4())));
        std::fs::create_dir(&fixture.0)?;
        let config = fixture.0.join("gateway.yaml");
        std::fs::write(&config, format!(
            "broker:\n  backend: fake\nauth:\n  enabled_scopes: [ibkr:health:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: OFFICIAL_MCP_TEST_AUDIT_KEY\n",
            fixture.0.join("audit.sqlite3").display()
        ))?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        command.args(["--config"]).arg(&config)
            .args(["mcp", "serve", "--transport", "stdio"])
            .env("OFFICIAL_MCP_TEST_AUDIT_KEY", "synthetic-independent-mcp-test-audit-key-32-bytes");
        let client = ().serve(TokioChildProcess::new(command)?).await?;
        let info = client.peer_info().ok_or("SDK did not receive server info")?;
        let info = serde_json::to_value(info)?;
        assert_eq!(info["serverInfo"]["name"], "ibkr-agent-gateway");
        assert_eq!(info["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert!(info["capabilities"]["tools"].is_object());
        let tools = client.list_all_tools().await?;
        assert_eq!(tools.len(), 5, "scope-limited configuration must be selected");
        assert!(tools.iter().all(|tool| tool.name != "ibkr_accounts_list"));
        for tool in &tools {
            let serialized = serde_json::to_value(tool)?;
            jsonschema::validator_for(&serialized["inputSchema"])?;
            jsonschema::validator_for(&serialized["outputSchema"])?;
        }
        let health = client.call_tool(CallToolRequestParams::new("ibkr_health")
            .with_arguments(Default::default())).await?;
        assert_eq!(health.is_error, Some(false));
        let structured = health.structured_content.as_ref().ok_or("missing structured output")?;
        assert_eq!(structured["data"], json!({"gateway":"ok","read_only":true}));
        let schema: Value = serde_json::to_value(tools.iter().find(|tool| tool.name == "ibkr_health")
            .ok_or("health tool not discovered")?)?;
        assert!(jsonschema::is_valid(&schema["outputSchema"], structured));
        let denied = client.call_tool(CallToolRequestParams::new("ibkr_accounts_list")
            .with_arguments(Default::default())).await;
        let safe_error = denied.err().ok_or("unscoped account call succeeded")?.to_string();
        assert!(safe_error.contains("AuthMissingScope"));
        assert!(!safe_error.contains("synthetic-independent-mcp-test-audit-key"));
        client.cancel().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    }).await??;
    Ok(())
}

#[tokio::test]
async fn documented_analytics_work_on_the_generated_research_profile() -> TestResult {
    tokio::time::timeout(Duration::from_secs(30), run_analytical_examples()).await?
}

async fn run_analytical_examples() -> TestResult {
    let home =
        Fixture(std::env::temp_dir().join(format!("ibkr-insights-{}", uuid::Uuid::new_v4())));
    let init = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .args([
            "init",
            "--non-interactive",
            "--client",
            "generic",
            "--profile",
            "research",
            "--directory",
        ])
        .arg(&home.0)
        .output()
        .await?;
    assert!(init.status.success());
    let launcher: Value = serde_json::from_slice(&std::fs::read(home.0.join("generic.json"))?)?;
    let mut command = Command::new(launcher["command"].as_str().ok_or("command")?);
    command
        .args(serde_json::from_value::<Vec<String>>(
            launcher["args"].clone(),
        )?)
        .current_dir(&home.0);
    let client = ().serve(TokioChildProcess::new(command)?).await?;
    let tools = client.list_all_tools().await?;
    assert!(
        !tools
            .iter()
            .any(|t| t.name.ends_with("submit") || t.name == "ibkr_limits_status")
    );
    let order = json!({
        "account_id":"DU1234567", "symbol":"AAPL", "side":"buy", "quantity":"1",
        "order_type":"limit", "limit_price":"100", "time_in_force":"day"
    });
    let preview = client
        .call_tool(
            CallToolRequestParams::new("ibkr_order_preview")
                .with_arguments(serde_json::from_value(order)?),
        )
        .await?
        .structured_content
        .ok_or("preview")?;
    let preview_id = preview.pointer("/data/preview_id").ok_or("preview_id")?;
    let mut seen = std::collections::BTreeSet::new();
    let mut snapshot = None;
    for line in include_str!("../docs/agent-analytics.md")
        .lines()
        .filter(|l| l.starts_with("{\"name\":"))
    {
        let mut params: Value = serde_json::from_str(line)?;
        let name = params["name"].as_str().ok_or("name")?.to_owned();
        assert!(seen.insert(name.clone()));
        let entry = tools
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| format!("{name} missing from research profile"))?;
        let schema = serde_json::to_value(entry)?;
        assert_eq!(schema["annotations"]["readOnlyHint"], true, "{name}");
        assert!(
            jsonschema::is_valid(&schema["inputSchema"], &params["arguments"]),
            "{name}"
        );
        if name == "ibkr_order_impact" {
            params["arguments"]["preview_id"] = preview_id.clone();
        }
        if name == "ibkr_portfolio_changes" {
            params["arguments"]["previous"] = snapshot.take().ok_or("exposure snapshot")?;
        }
        let response = client
            .call_tool(
                CallToolRequestParams::new(name.clone())
                    .with_arguments(serde_json::from_value(params["arguments"].take())?),
            )
            .await?;
        assert_eq!(
            response.is_error,
            Some(false),
            "{name}: {:?}",
            response.content
        );
        let result = response.structured_content.ok_or("structured content")?;
        assert!(
            jsonschema::is_valid(&schema["outputSchema"], &result),
            "{name}"
        );
        let data = &result["data"];
        assert_eq!(data["backend"], "fake", "{name}");
        match name.as_str() {
            "ibkr_portfolio_exposure" => snapshot = Some(data["snapshot"].clone()),
            "ibkr_portfolio_changes" => assert_eq!(data["changes"], json!([])),
            "ibkr_order_impact" => assert_eq!(data["broker_submitted"], false),
            "ibkr_order_reconciliation" => assert_eq!(data["retry_safe"], false),
            _ => {}
        }
    }
    assert_eq!(seen.len(), 17);
    client.cancel().await?;
    Ok(())
}
