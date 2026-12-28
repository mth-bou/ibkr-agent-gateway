use ibkr_agent_gateway::testing::mcp::broker_tool_schemas;

#[test]
fn mcp_output_schemas_advertise_redaction_boundary() {
    for tool in broker_tool_schemas() {
        assert_eq!(
            tool.output_schema["x-redaction"],
            "tokens,cookies,credentials,headers,local_paths"
        );
    }
}

#[test]
fn stdio_and_cli_redact_nested_broker_payloads_and_errors() -> Result<(), Box<dyn std::error::Error>>
{
    use serde_json::{Value, json};
    use std::io::Write;
    use std::process::{Command, Stdio};
    let root = std::env::temp_dir().join(format!("ibkr-redaction-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    let fixture = json!({"account_id":"DU123", "positions":[{"symbol":"AAPL", "Access_Token":"synthetic-access",
        "nested":{"Cookie":"synthetic-cookie", "authorization":"Bearer synthetic-auth",
            "X-Api-Key":"synthetic-header-key", "privateKey":"synthetic-private-key", "clientSecret":"synthetic-client-secret"}}],
        "note":"Bearer synthetic-value", "password":"synthetic-password", "local_path":"/home/synthetic/private"});
    std::fs::write(root.join("portfolio_snapshot.json"), fixture.to_string())?;
    let config = root.join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: fake\n  fixture_root: {}\nauth:\n  enabled_scopes: [ibkr:health:read, ibkr:portfolio:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: TEST_REDACTION_AUDIT_KEY\nsafety: {{}}\n",
            root.display(),
            root.join("audit.sqlite3").display()
        ),
    )?;
    let base = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        command
            .args(["--config", config.to_str().unwrap_or_default(), "--json"])
            .env(
                "TEST_REDACTION_AUDIT_KEY",
                "synthetic-redaction-key-at-least-32-bytes",
            );
        command
    };
    let mut child = base()
        .args(["mcp", "serve", "--transport", "stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"ibkr_account_summary","arguments":{"account_id":"DU123"}}});
    child
        .stdin
        .take()
        .ok_or("stdin")?
        .write_all(format!("{request}\n").as_bytes())?;
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: Value = serde_json::from_slice(&output.stdout)?;
    let payload: Value = serde_json::from_str(
        response["result"]["content"][0]["text"]
            .as_str()
            .ok_or("text")?,
    )?;
    assert_eq!(payload["account_id"], "DU123");
    assert_eq!(payload["positions"][0]["symbol"], "AAPL");
    assert_eq!(payload["positions"][0]["Access_Token"], "[REDACTED]");
    assert_eq!(payload["positions"][0]["nested"]["Cookie"], "[REDACTED]");
    assert_eq!(payload["note"], "[REDACTED]");
    let cli = base()
        .args(["account", "summary", "--account", "DU123"])
        .output()?;
    assert!(cli.status.success());
    for rendered in [
        String::from_utf8(output.stdout)?,
        String::from_utf8(cli.stdout)?,
    ] {
        for marker in [
            "synthetic-access",
            "synthetic-cookie",
            "synthetic-auth",
            "synthetic-value",
            "synthetic-password",
            "synthetic-header-key",
            "synthetic-private-key",
            "synthetic-client-secret",
            "/home/synthetic",
        ] {
            assert!(!rendered.contains(marker), "output leaks {marker}");
        }
    }
    // Untrusted tool names are reflected in errors; they must pass the same boundary.
    let mut child = base()
        .args(["mcp", "serve", "--transport", "stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call", "params":{"name":"Bearer synthetic-error","arguments":{}}});
    child
        .stdin
        .take()
        .ok_or("stdin")?
        .write_all(format!("{request}\n").as_bytes())?;
    let output = child.wait_with_output()?;
    assert!(!String::from_utf8(output.stdout)?.contains("synthetic-error"));
    std::fs::remove_dir_all(root)?;
    Ok(())
}
