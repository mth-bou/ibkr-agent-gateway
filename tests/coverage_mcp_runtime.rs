use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn real_stdio_recovers_after_bad_frames_and_keeps_notifications_silent()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("ibkr-stdio-recovery-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    let config = root.join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: fake\nauth:\n  enabled_scopes: [ibkr:health:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: MCP_RECOVERY_AUDIT_KEY\nsafety: {{}}\n",
            root.join("audit.sqlite3").display()
        ),
    )?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .args([
            "--config",
            config.to_str().ok_or("config")?,
            "mcp",
            "serve",
            "--transport",
            "stdio",
        ])
        .env(
            "MCP_RECOVERY_AUDIT_KEY",
            "synthetic-mcp-recovery-test-key-32-bytes",
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    input.write_all(b"  \n{\n\xff\n")?;
    for request in [
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":3,"method":"synthetic_missing_method"}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ibkr_health"}}),
    ] {
        writeln!(input, "{request}")?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses = String::from_utf8(output.stdout)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        responses.len(),
        4,
        "a notification or empty line produced a response"
    );
    assert_eq!(responses[0]["error"]["code"], -32700);
    assert_eq!(responses[1]["error"]["code"], -32700);
    assert_eq!(responses[2]["error"]["code"], -32601);
    assert_eq!(responses[3]["id"], 4);
    assert_eq!(responses[3]["result"]["isError"], false);
    assert_eq!(
        responses[3]["result"]["structuredContent"]["data"]["gateway"],
        "ok"
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}
