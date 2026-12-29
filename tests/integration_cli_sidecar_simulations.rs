use serde_json::Value;
use std::process::Output;

#[path = "common/cli_home.rs"]
mod cli_home;

fn sidecar(args: &[&str], json: bool) -> std::io::Result<Output> {
    let home = cli_home::Home::new()?;
    let mut command = home.command(env!("CARGO_BIN_EXE_ibkr-agent"));
    if json {
        command.arg("--json");
    }
    command.arg("sidecar").args(args).output()
}

#[test]
fn legacy_pairing_revoke_fails_and_directs_the_operator_to_the_durable_command()
-> Result<(), Box<dyn std::error::Error>> {
    for json in [true, false] {
        let reply = sidecar(
            &["pairing", "revoke", "--pairing-id", "pairing-example"],
            json,
        )?;
        assert!(!reply.status.success());
        assert!(reply.stdout.is_empty());
        let error = String::from_utf8(reply.stderr)?;
        assert!(error.contains("No pairing was revoked"), "{error}");
        assert!(error.contains("sidecar revoke --settings"), "{error}");
    }
    Ok(())
}

#[test]
fn local_sidecar_records_are_explicit_simulations_and_preserve_their_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let commands: &[(&[&str], &str)] = &[
        (
            &["identity", "create", "--public-key", "test-public-key"],
            "sidecar_id",
        ),
        (
            &[
                "pairing",
                "create",
                "--remote-instance-id",
                "remote",
                "--sidecar-id",
                "local",
                "--user-id",
                "local-user",
            ],
            "pairing_id",
        ),
        (
            &[
                "session",
                "create",
                "--remote-instance-id",
                "remote",
                "--sidecar-id",
                "local",
            ],
            "relay_session_id",
        ),
        (
            &[
                "relay",
                "accept",
                "--remote-instance-id",
                "remote",
                "--sidecar-id",
                "local",
                "--tool-name",
                "ibkr_health",
                "--scope",
                "ibkr:health:read",
            ],
            "forwarded_request",
        ),
    ];
    for (args, field) in commands {
        let reply = sidecar(args, true)?;
        assert!(
            reply.status.success(),
            "{}",
            String::from_utf8_lossy(&reply.stderr)
        );
        let body: Value = serde_json::from_slice(&reply.stdout)?;
        assert_eq!(body["simulation"], true, "{body}");
        assert!(body.get(field).is_some(), "{body}");
        let reply = sidecar(args, false)?;
        assert!(reply.status.success());
        assert!(String::from_utf8(reply.stdout)?.contains("Local simulation"));
    }
    Ok(())
}
