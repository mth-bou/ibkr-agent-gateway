//! Exercise OS environment and process boundaries without modifying the parent process.
use std::process::Command;

type TestResult = Result<(), Box<dyn std::error::Error>>;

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
    let config = std::env::temp_dir().join(format!("{}.json", uuid::Uuid::new_v4()));
    std::fs::write(
        &config,
        serde_json::to_vec(&json!({
            "broker":{"backend":"sidecar_relay","base_url":server.uri()},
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
    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["mode"], "relay");
    assert_eq!(result["accounts"], "skipped_missing_scope");
    server.verify().await;
    server.reset().await;
    let failed = doctor.output().await?;
    std::fs::remove_file(config)?;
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
