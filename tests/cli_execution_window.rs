//! Exercise the inclusive lower bound against the bundled demo execution.
use serde_json::Value;
use std::process::{Command, Output};

fn executions(from: &str, fixture: Option<&str>) -> std::io::Result<Output> {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&dir)?;
    let mut broker = serde_json::json!({"backend":"fake"});
    if let Some(rows) = fixture {
        broker["fixture_root"] = serde_json::json!(dir);
        std::fs::write(dir.join("executions_list.json"), rows)?;
    }
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_vec(&serde_json::json!({
            "broker":broker,
            "auth":{"enabled_scopes":["ibkr:orders:read"]},
            "audit":{"sqlite_path":"sqlite::memory:","hmac_secret_env":"IBKR_EXECUTIONS_TEST_KEY"}
        }))?,
    )?;
    let output = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .env("IBKR_EXECUTIONS_TEST_KEY", uuid::Uuid::new_v4().to_string())
        .arg("--config")
        .arg(dir.join("config.json"))
        .args([
            "executions",
            "list",
            "--account",
            "DU1234567",
            "--from",
            from,
            "--json",
        ])
        .output()?;
    std::fs::remove_dir_all(dir)?;
    Ok(output)
}

#[test]
fn execution_filter_compares_instants_including_the_start() -> Result<(), Box<dyn std::error::Error>>
{
    let boundary = executions("2026-05-14T01:00:00+01:00", None)?;
    assert!(boundary.status.success());
    let rows: Vec<Value> = serde_json::from_slice(&boundary.stdout)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["executed_at"], "2026-05-14T00:00:00Z");
    let later = executions("2026-05-14T00:00:00.001Z", None)?;
    assert!(later.status.success());
    assert!(serde_json::from_slice::<Vec<Value>>(&later.stdout)?.is_empty());
    Ok(())
}

#[test]
fn malformed_execution_bound_reports_an_input_error() -> Result<(), Box<dyn std::error::Error>> {
    let output = executions("not-a-date", None)?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(error["code"], "INPUT_INVALID_TIME_RANGE");
    assert!(error["audit_event_id"].is_string());
    Ok(())
}

#[test]
fn incomplete_broker_rows_cannot_silently_truncate_a_filtered_report()
-> Result<(), Box<dyn std::error::Error>> {
    let output = executions(
        "2026-05-01T00:00:00Z",
        Some(r#"[{"executed_at":"2026-05-14T00:00:00Z"},{}]"#),
    )?;
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stderr)?["code"],
        "BROKER_RESPONSE_INVALID"
    );
    Ok(())
}
