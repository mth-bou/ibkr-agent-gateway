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
