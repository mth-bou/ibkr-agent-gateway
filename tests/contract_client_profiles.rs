//! Execute shipped client launch arguments against the real CLI.
//! These contracts do not start or qualify Cursor or Continue themselves.
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn example(file: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/mcp-clients")
        .join(file);
    if file
        .extension()
        .is_some_and(|extension| extension == "yaml")
    {
        return Ok(config::Config::builder()
            .add_source(config::File::from(file))
            .build()?
            .try_deserialize()?);
    }
    Ok(serde_json::from_slice(&std::fs::read(file)?)?)
}
fn server_entry(profile: &Value) -> Result<&Value, Box<dyn std::error::Error>> {
    if let Some(servers) = profile.get("mcpServers") {
        if let Some(servers) = servers.as_array() {
            return servers
                .first()
                .ok_or_else(|| "missing client server entry".into());
        }
        return servers
            .get("ibkr-agent-gateway")
            .ok_or_else(|| "missing client server entry".into());
    }
    Ok(profile)
}
fn launch_arguments(
    entry: &Value,
    selected: &Path,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut args = entry["args"]
        .as_array()
        .ok_or("missing launch arguments")?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or("nonstring launch argument")
        })
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(index) = args.iter().position(|arg| arg == "--config") {
        *args
            .get_mut(index + 1)
            .ok_or("missing config path argument")? =
            selected.to_str().ok_or("non UTF-8 test path")?.to_owned();
    }
    Ok(args)
}
async fn selected_configuration_is_observable(profile_name: &str) -> TestResult {
    let profile = example(profile_name)?;
    let entry = server_entry(&profile)?;
    assert_eq!(entry["command"], "ibkr-agent");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/auth/status"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"authenticated":true,"connected":true,"competing":false})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/tickle"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"iserver":{"authStatus":{"authenticated":true,"connected":true,"competing":false}}}))).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/portfolio/accounts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"accountId":"DU-PROFILE-SELECTED","currency":"USD"}])),
        )
        .mount(&server)
        .await;
    let root = std::env::temp_dir().join(format!("ibkr-client-profile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    let selected = root.join("selected.yaml");
    std::fs::write(
        &selected,
        format!(
            "broker:\n  backend: client_portal_gateway\n  base_url: {}\nauth:\n  enabled_scopes: [ibkr:health:read, ibkr:accounts:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: IBKR_AUDIT_HMAC_SECRET\n",
            server.uri(),
            root.join("audit.sqlite3").display()
        ),
    )?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
    command
        .args(launch_arguments(entry, &selected)?)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // MCP clients may forward only explicitly configured environment values.
        .env_clear()
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Winsock needs SystemRoot to locate its providers even for loopback.
    // Keep the rest of the parent environment isolated from the profile.
    #[cfg(windows)]
    command.env(
        "SystemRoot",
        std::env::var_os("SystemRoot").ok_or("missing Windows SystemRoot")?,
    );
    if let Some(environment) = entry["env"].as_object() {
        for (name, value) in environment {
            let expected = if profile_name == "cursor.json" {
                "${env:IBKR_AUDIT_HMAC_SECRET}"
            } else {
                "${{ secrets.IBKR_AUDIT_HMAC_SECRET }}"
            };
            assert_eq!(name, "IBKR_AUDIT_HMAC_SECRET");
            assert_eq!(
                value, expected,
                "profile must reference a client-resolved secret"
            );
            command.env(name, "synthetic-profile-audit-key-at-least-32-bytes");
        }
    }
    // Reproduce the old profiles exactly: their IBKR_CONFIG variable was supplied
    // but never read by Clap. New profiles select the same file via --config.
    if entry["env"].get("IBKR_CONFIG").is_some() {
        command.env("IBKR_CONFIG", &selected);
    }
    let mut child = command.spawn()?;
    let mut input = child.stdin.take().ok_or("missing child stdin")?;
    for request in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"profile-contract","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ibkr_accounts_list","arguments":{}}}),
    ] {
        writeln!(input, "{request}")?;
    }
    drop(input);
    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(
        output.status.success(),
        "{profile_name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses: Vec<Value> = String::from_utf8(output.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let listed = responses
        .iter()
        .find(|response| response["id"] == 2)
        .ok_or("missing tool discovery response")?;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .ok_or("missing tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "ibkr_health",
            "ibkr_backend_status",
            "ibkr_session_requirements",
            "ibkr_session_renew",
            "ibkr_kill_switch_status",
            "ibkr_accounts_list",
            "ibkr_account_metadata"
        ],
        "{profile_name} ignored the operator's scope configuration"
    );
    let called = responses
        .iter()
        .find(|response| response["id"] == 3)
        .ok_or("missing account read response")?;
    assert_eq!(
        called["result"]["isError"], false,
        "{profile_name}: ibkr_accounts_list failed: {called}"
    );
    assert_eq!(
        called["result"]["structuredContent"]["data"][0]["account_id"], "DU-PROFILE-SELECTED",
        "{profile_name} silently selected the default fake backend"
    );
    assert!(
        root.join("audit.sqlite3").is_file(),
        "selected durable audit database was not used"
    );
    assert!(
        server
            .received_requests()
            .await
            .ok_or("missing captured broker reads")?
            .iter()
            .any(|request| request.url.path() == "/portfolio/accounts")
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn cursor_stdio_profile_selects_the_operator_config_in_the_real_cli() -> TestResult {
    selected_configuration_is_observable("cursor.json").await
}
#[tokio::test]
async fn continue_json_profile_selects_the_operator_config_in_the_real_cli() -> TestResult {
    selected_configuration_is_observable("continue.json").await
}

#[test]
fn stdio_profiles_refuse_a_missing_selected_config_instead_of_starting_defaults() -> TestResult {
    for profile_name in [
        "cursor.json",
        "continue.json",
        "continue.yaml",
        "generic-inspector.json",
    ] {
        let profile = example(profile_name)?;
        let entry = server_entry(&profile)?;
        let absent =
            std::env::temp_dir().join(format!("ibkr-client-missing-{}.yaml", uuid::Uuid::new_v4()));
        let output = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .args(launch_arguments(entry, &absent)?)
            .args(["--describe", "--json"])
            .env("IBKR_CONFIG", &absent)
            .output()?;
        assert!(
            !output.status.success(),
            "{profile_name} ignored a missing operator config and silently started defaults"
        );
        let error: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], "CONFIG_INVALID");
    }
    Ok(())
}

// Vendor reference checked 2026-10-22: https://cursor.com/docs/mcp and
// https://docs.continue.dev/customize/deep-dives/mcp (Cursor-compatible JSON).
#[test]
fn json_client_profiles_use_documented_map_entries_and_explicit_stdio_type() -> TestResult {
    for name in ["cursor.json", "continue.json"] {
        let profile = example(name)?;
        let servers = profile["mcpServers"]
            .as_object()
            .ok_or("client import requires the Cursor-compatible server-name map")?;
        assert_eq!(servers.len(), 1);
        let entry = servers
            .get("ibkr-agent-gateway")
            .ok_or("missing named server")?;
        assert_eq!(entry["type"], "stdio");
        assert_eq!(entry["command"], "ibkr-agent");
        assert!(
            entry["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == "--config"))
        );
        assert!(
            entry["env"].get("IBKR_CONFIG").is_none(),
            "environment-only IBKR_CONFIG cannot select a CLI configuration"
        );
    }
    Ok(())
}

// Native standalone block metadata: https://docs.continue.dev/reference#mcpservers
#[tokio::test]
async fn native_continue_yaml_has_required_metadata_and_selects_the_operator_config() -> TestResult
{
    let profile = example("continue.yaml")?;
    assert!(
        profile["name"]
            .as_str()
            .is_some_and(|name| !name.is_empty())
    );
    assert!(
        profile["version"]
            .as_str()
            .is_some_and(|version| !version.is_empty())
    );
    assert_eq!(profile["schema"], "v1");
    assert_eq!(profile["mcpServers"][0]["type"], "stdio");
    selected_configuration_is_observable("continue.yaml").await
}

// Static public-client OAuth fields and env interpolation: https://cursor.com/docs/mcp
#[test]
fn cursor_remote_oauth_template_is_https_read_only_and_has_no_embedded_secret() -> TestResult {
    let profile = example("cursor-remote-oauth.json")?;
    let entry = &profile["mcpServers"]["ibkr-agent-gateway-remote"];
    let endpoint = url::Url::parse(entry["url"].as_str().ok_or("missing remote URL")?)?;
    assert_eq!(endpoint.scheme(), "https");
    assert_eq!(endpoint.path(), "/mcp");
    assert!(entry.get("command").is_none());
    assert!(entry.get("headers").is_none());
    assert!(entry["auth"].get("CLIENT_SECRET").is_none());
    assert_eq!(
        entry["auth"]["CLIENT_ID"],
        "${env:IBKR_MCP_OAUTH_CLIENT_ID}"
    );
    let scopes = entry["auth"]["scopes"]
        .as_array()
        .ok_or("missing requested read scopes")?;
    assert!(!scopes.is_empty());
    assert!(
        scopes
            .iter()
            .all(|scope| scope.as_str().is_some_and(|scope| scope.ends_with(":read")))
    );
    Ok(())
}
