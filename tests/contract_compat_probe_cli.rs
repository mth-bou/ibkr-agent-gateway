//! Diagnostics must not silently load broker defaults or accept insecure targets.
use serde_json::Value;
use std::process::Command;

#[test]
fn deployment_probe_is_standalone_and_refuses_missing_credentials_or_insecure_urls()
-> Result<(), Box<dyn std::error::Error>> {
    let absent = format!("R054_MISSING_{}", uuid::Uuid::new_v4().simple());
    for (endpoint, expected) in [
        ("http://127.0.0.1:1/mcp", "Probe URLs must be HTTPS"),
        ("http://unsafe.invalid/mcp", "Probe URLs must be HTTPS"),
        (
            "https://example.invalid/mcp",
            "Probe token environment variable is unavailable",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .args([
                "--config",
                "/definitely-absent/r054.yaml",
                "--json",
                "compat-probe",
                "--endpoint",
                endpoint,
                "--issuer",
                "https://issuer.invalid/",
                "--token-env",
                &absent,
            ])
            .output()?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], "CONFIG_INVALID");
        assert!(
            error["message"]
                .as_str()
                .ok_or("missing message")?
                .contains(expected)
        );
        assert!(!error.to_string().contains("r054.yaml"));
    }
    Ok(())
}
