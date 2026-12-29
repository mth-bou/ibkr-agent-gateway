#[tokio::test]
async fn cli_health_backend_session_and_accounts_commands_run()
-> Result<(), Box<dyn std::error::Error>> {
    ibkr_agent_gateway::cli::run_from_args(["ibkr-agent", "health", "--json"]).await?;
    ibkr_agent_gateway::cli::run_from_args(["ibkr-agent", "backend", "status", "--json"]).await?;
    ibkr_agent_gateway::cli::run_from_args(["ibkr-agent", "session", "requirements", "--json"])
        .await?;
    ibkr_agent_gateway::cli::run_from_args(["ibkr-agent", "accounts", "list", "--json"]).await?;
    ibkr_agent_gateway::cli::run_from_args([
        "ibkr-agent",
        "mcp",
        "serve",
        "--transport",
        "stdio",
        "--describe",
        "--json",
    ])
    .await?;
    Ok(())
}

#[test]
fn unconfigured_mcp_demo_only_advertises_portfolio_reads() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = std::env::temp_dir().join(format!("ibkr-demo-scopes-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .args([
            "mcp",
            "serve",
            "--transport",
            "stdio",
            "--describe",
            "--json",
        ])
        .env("TMPDIR", &dir)
        .env("TMP", &dir)
        .env("TEMP", &dir)
        .output()?;
    std::fs::remove_dir_all(dir)?;
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let tools = report["tools"].as_array().ok_or("missing tools")?;
    assert!(tools.iter().any(|name| name == "ibkr_portfolio_snapshot"));
    assert!(
        tools
            .iter()
            .all(|name| !name.as_str().unwrap_or_default().contains("order"))
    );
    Ok(())
}
