//! Exercise OS environment and process boundaries without modifying the parent process.
use std::process::Command;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
    command.arg("--json");
    command
}

fn configuration_error(command: &mut Command) -> Result<String, Box<dyn std::error::Error>> {
    let output = command.output()?;
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
    let error: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(error["code"], "CONFIG_INVALID");
    Ok(error["message"]
        .as_str()
        .ok_or("missing message")?
        .to_owned())
}

#[cfg(unix)]
#[test]
fn doctor_does_not_fall_back_to_demo_on_an_unusable_home_path() -> TestResult {
    let relative = configuration_error(command().env("HOME", "relative").arg("doctor"))?;
    assert!(relative.contains("home directory"));
    let file = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::write(&file, b"")?;
    let inaccessible = configuration_error(command().env("HOME", &file).arg("doctor"))?;
    std::fs::remove_file(file)?;
    assert!(inaccessible.contains("Cannot access"));
    Ok(())
}

#[test]
fn missing_resolution_evidence_stops_before_opening_a_database() -> TestResult {
    let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    for evidence in ["   ", &"x".repeat(257)] {
        let message = configuration_error(
            command()
                .env("IBKR_TEST_KEY", uuid::Uuid::new_v4().to_string())
                .args(["state", "resolve-live", "--database"])
                .arg(&path)
                .args([
                    "--account",
                    "U1234567",
                    "--idempotency-key",
                    "unused",
                    "--confirm-not-applied",
                    "--hmac-secret-env",
                    "IBKR_TEST_KEY",
                    "--evidence-reference",
                    evidence,
                ]),
        )?;
        assert!(message.contains("evidence"));
        assert!(!path.exists());
    }
    Ok(())
}

#[test]
fn compatibility_probe_on_unavailable_loopback_root_redacts_the_configured_token() -> TestResult {
    let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
    let url = format!("https://{}/", socket.local_addr()?);
    drop(socket);
    let secret = "local.probe.sentinel";
    let message = configuration_error(command().env("IBKR_TEST_PROBE", secret).args([
        "compat-probe",
        "--endpoint",
        &url,
        "--issuer",
        "https://issuer.invalid/",
        "--token-env",
        "IBKR_TEST_PROBE",
    ]))?;
    assert!(!message.contains(secret));
    assert!(message.contains("request") || message.contains("exchange"));
    Ok(())
}

async fn run_doctor(
    backend: &str,
    server: &wiremock::MockServer,
) -> TestResult<std::process::Output> {
    use serde_json::json;
    let config = std::env::temp_dir().join(format!("{}.json", uuid::Uuid::new_v4()));
    std::fs::write(
        &config,
        serde_json::to_vec(&json!({
            "broker":{"backend":backend,"base_url":server.uri()},
            "auth":{"enabled_scopes":["ibkr:health:read"]},
            "audit":{"sqlite_path":"sqlite::memory:","hmac_secret_env":"IBKR_TEST_KEY"}
        }))?,
    )?;
    let mut doctor = tokio::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
    doctor
        .env("IBKR_TEST_KEY", uuid::Uuid::new_v4().to_string())
        .env("IBKR_RELAY_GATEWAY_TOKEN", uuid::Uuid::new_v4().to_string())
        .arg("--config")
        .arg(&config)
        .args(["doctor", "--json"]);
    let output = doctor.output().await?;
    std::fs::remove_file(config)?;
    Ok(output)
}

#[tokio::test]
async fn relay_diagnostics_use_the_session_probe_and_skip_ungranted_account_reads() -> TestResult {
    use serde_json::json;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1/broker"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Ok": {"status":"usable", "backend":"client_portal_gateway", "checked_at":"2026-10-12T10:00:00Z", "last_keepalive_at":null}
        }))).expect(1).mount(&server).await;
    let output = run_doctor("sidecar_relay", &server).await?;
    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["mode"], "relay");
    assert_eq!(result["accounts"], "skipped_missing_scope");
    server.verify().await;
    server.reset().await;
    let failed = run_doctor("sidecar_relay", &server).await?;
    assert!(!failed.status.success());
    let error: serde_json::Value = serde_json::from_slice(&failed.stderr)?;
    assert!(
        error["user_action"]
            .as_str()
            .ok_or("missing guidance")?
            .contains("pairing")
    );
    Ok(())
}

#[test]
fn init_rejects_an_existing_profile_before_loading_any_settings() -> TestResult {
    let message = configuration_error(command().args(["--config", "missing.json", "init"]))?;
    assert!(message.contains("--directory"));
    Ok(())
}

#[tokio::test]
async fn remote_startup_reports_a_busy_port_without_disclosing_token_material() -> TestResult {
    use serde_json::{Value, json};
    let occupied = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = occupied.local_addr()?.to_string();
    let config = std::env::temp_dir().join(format!("{}.json", uuid::Uuid::new_v4()));
    let token = uuid::Uuid::new_v4().to_string();
    let settings = json!({
        "broker":{"backend":"fake"},
        "auth":{"profile":"read-only"},
        "audit":{"sqlite_path":"sqlite::memory:","hmac_secret_env":"IBKR_TEST_KEY"},
        "safety":{"remote_mcp_enabled":true},
        "remote_mcp":{
            "enabled":true, "resource":"https://gateway.invalid/mcp",
            "audiences":["https://gateway.invalid/mcp"], "issuer":"https://issuer.invalid/",
            "jwks_url":"https://issuer.invalid/keys", "allowed_scopes":["ibkr:health:read"],
            "token_id_hmac_secret_env":"IBKR_TEST_TOKEN"
        }
    });
    std::fs::write(&config, serde_json::to_vec(&settings)?)?;
    let mut server = tokio::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
    server
        .kill_on_drop(true)
        .env("IBKR_TEST_KEY", uuid::Uuid::new_v4().to_string())
        .env("IBKR_TEST_TOKEN", &token)
        .args(["--json", "--config"])
        .arg(&config)
        .args([
            "mcp",
            "serve",
            "--transport",
            "http",
            "--enable-remote-mcp",
            "--bind",
            &address,
        ]);
    let output =
        tokio::time::timeout(std::time::Duration::from_secs(10), server.output()).await??;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(error["code"], "BROKER_BACKEND_UNAVAILABLE", "{error}");
    assert!(
        error["message"]
            .as_str()
            .ok_or("missing message")?
            .contains(&address)
    );
    assert!(!error.to_string().contains(&token));

    let message = configuration_error(
        command()
            .env_remove("IBKR_TEST_TOKEN")
            .env("IBKR_TEST_KEY", uuid::Uuid::new_v4().to_string())
            .arg("--config")
            .arg(&config)
            .arg("health"),
    )?;
    std::fs::remove_file(config)?;
    assert!(message.contains("remote_mcp.token_id_hmac_secret_env"));
    assert!(!message.contains("IBKR_TEST_TOKEN"));
    Ok(())
}

#[test]
fn doctor_rejects_nonusable_sessions_even_without_a_broker_error_code() -> TestResult {
    use serde_json::json;
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&root)?;
    let config = root.join("config.json");
    std::fs::write(
        &config,
        serde_json::to_vec(&json!({
            "broker":{"backend":"fake","fixture_root":root},
            "auth":{"enabled_scopes":["ibkr:health:read"]},
            "audit":{"sqlite_path":"sqlite::memory:","hmac_secret_env":"IBKR_TEST_KEY"}
        }))?,
    )?;
    for (status, code) in [
        ("manual_action_required", "BROKER_SESSION_REQUIRED"),
        ("unavailable", "BROKER_BACKEND_UNAVAILABLE"),
    ] {
        std::fs::write(
            root.join("session_status_usable.json"),
            serde_json::to_vec(&json!({
                "status":status,"backend":"fake","checked_at":"2026-10-12T10:00:00Z","last_keepalive_at":null
            }))?,
        )?;
        let output = command()
            .env("IBKR_TEST_KEY", uuid::Uuid::new_v4().to_string())
            .arg("--config")
            .arg(&config)
            .arg("doctor")
            .output()?;
        assert_eq!(output.status.code(), Some(3));
        let error: serde_json::Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], code);
        assert!(
            error["user_action"]
                .as_str()
                .ok_or("missing guidance")?
                .contains("fixture_root")
        );
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn unsafe_profile_paths_and_unreadable_keys_fail_before_creating_output() -> TestResult {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&dir)?;
    for invalid in ["profile\nname", "profile%20name", "profile#1"] {
        let path = dir.join(invalid);
        let message = configuration_error(command().args(["init", "--directory"]).arg(&path))?;
        assert!(!message.contains(invalid));
        assert!(!path.exists());
    }
    let key = dir.join("invalid.key");
    std::fs::write(&key, [0xff; 64])?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    }
    let output = dir.join("backup.ibkr");
    let message = configuration_error(
        command()
            .args(["state", "backup", "--database"])
            .arg(dir.join("missing.db"))
            .arg("--output")
            .arg(&output)
            .arg("--hmac-secret-file")
            .arg(&key),
    )?;
    assert!(message.contains("secret file"));
    assert!(!output.exists());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn malformed_broker_login_response_never_reaches_diagnostic_output() -> TestResult {
    use serde_json::json;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/auth/status"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"authenticated":"private-session-value"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let failed = run_doctor("client_portal_gateway", &server).await?;
    assert!(!failed.status.success());
    assert!(!String::from_utf8_lossy(&failed.stderr).contains("private-session-value"));
    let error: serde_json::Value = serde_json::from_slice(&failed.stderr)?;
    assert_eq!(error["code"], "BROKER_RESPONSE_INVALID");
    assert!(
        error["user_action"]
            .as_str()
            .ok_or("missing guidance")?
            .contains("base_url")
    );
    Ok(())
}
