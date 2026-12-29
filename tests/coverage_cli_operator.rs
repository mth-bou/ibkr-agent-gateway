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
