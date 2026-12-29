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

#[test]
fn simulation_cannot_be_enabled_by_flag_alone_or_on_a_gateway()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("ibkr-simulation-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    for (backend, transport, writer, allowed) in [
        ("", "stdio", "local-candidate", false),
        ("fake", "stdio", "local-candidate", true),
        ("fake", "http", "local-candidate", false),
        ("fake", "stdio", "client-portal", false),
        ("client_portal_gateway", "stdio", "local-candidate", false),
    ] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        command
            .current_dir(&dir)
            .env("TMPDIR", &dir)
            .env("TMP", &dir)
            .env("TEMP", &dir);
        if !backend.is_empty() {
            std::fs::write(
                dir.join("config.yaml"),
                format!(
                    "broker:\n  backend: {backend}\n  base_url: https://localhost:5000/v1/api/\nauth:\n  profile: paper\naudit:\n  sqlite_path: 'sqlite::memory:'\n  hmac_secret_env: TEST_SIM_KEY\npaper_trading:\n  enabled: true\n  allowed_accounts: [DU1234567]\n"
                ),
            )?;
            command
                .args(["--config", "config.yaml"])
                .env("TEST_SIM_KEY", "synthetic-simulation-fixture-key-00001");
        }
        let output = command
            .args([
                "mcp",
                "serve",
                "--describe",
                "--transport",
                transport,
                "--paper-broker",
                writer,
                "--enable-paper-simulation",
                "--json",
            ])
            .output()?;
        assert_eq!(
            output.status.success(),
            allowed,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if allowed {
            assert!(String::from_utf8_lossy(&output.stdout).contains("ibkr_paper_order_simulate"));
        } else {
            let error: serde_json::Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(error["code"], "CONFIG_INVALID");
        }
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn explicit_local_ca_applies_to_the_read_backend_and_both_writers()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("ibkr-local-ca-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    for (backend, ca, allowed) in [
        (
            "client_portal_gateway",
            "tests/fixtures/loopback-ca.pem",
            true,
        ),
        ("client_portal_gateway", "missing.pem", false),
        ("fake", "tests/fixtures/loopback-ca.pem", false),
    ] {
        let config = serde_json::json!({
            "broker":{"backend":backend, "base_url":"https://localhost:5000/v1/api/", "local_ca_file":ca},
            "auth":{"profile":"read-only"},
            "audit":{"sqlite_path":"sqlite::memory:","hmac_secret_env":"TEST_TLS_SECRET"}
        });
        let file = dir.join("gateway.json");
        std::fs::write(&file, serde_json::to_vec(&config)?)?;
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        command
            .arg("--config")
            .arg(file)
            .env(
                "TEST_TLS_SECRET",
                "synthetic-tls-key-at-least-thirty-two-bytes",
            )
            .env("IBKR_CPAPI_LOCAL_CA_FILE", "missing-env.pem");
        if backend == "fake" {
            command.arg("health");
        } else {
            command.args([
                "mcp",
                "serve",
                "--describe",
                "--transport",
                "stdio",
                "--live-broker",
                "client-portal",
                "--paper-broker",
                "client-portal",
            ]);
        }
        let output = command.output()?;
        assert_eq!(
            output.status.success(),
            allowed,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
