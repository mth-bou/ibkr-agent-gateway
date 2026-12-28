//! Exercises the configured read policy through the installed CLI boundary.
use std::process::Command;

#[test]
fn configured_market_policy_refuses_or_labels_stale_snapshots()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("ibkr-read-policy-{}", uuid::Uuid::new_v4()));
    let fixtures = root.join("fixtures");
    std::fs::create_dir_all(&fixtures)?;
    let quote = serde_json::json!({
        "contract_id":"265598","bid":null,"ask":null,"last":{"amount":"100","currency":"USD"},"currency":"USD",
        "source_timestamp":"2020-01-01T00:00:00Z","received_at":"2020-01-01T00:00:01Z",
        "data_status":"live","staleness_seconds":1,"warnings":[]
    });
    std::fs::write(
        fixtures.join("market_snapshot_live.json"),
        quote.to_string(),
    )?;
    let config = root.join("config.yaml");
    for (policy, success) in [("refuse", false), ("warn", true)] {
        std::fs::write(
            &config,
            format!(
                "broker:\n  backend: fake\n  fixture_root: {}\nauth:\n  enabled_scopes: [ibkr:marketdata:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: IBKR_READ_POLICY_TEST_KEY\nmarket_data:\n  max_snapshot_age_seconds: 10\n  allow_delayed: false\n  stale_policy: {}\n  missing_timestamp_policy: refuse\n",
                fixtures.display(),
                root.join("audit.db").display(),
                policy
            ),
        )?;
        let output = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .args([
                "--config",
                config.to_str().ok_or("config path")?,
                "market",
                "snapshot",
                "--contract-id",
                "265598",
                "--json",
            ])
            .env(
                "IBKR_READ_POLICY_TEST_KEY",
                "synthetic-market-policy-test-key-0001",
            )
            .output()?;
        assert_eq!(
            output.status.success(),
            success,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if success {
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(payload["data_status"], "stale");
            assert!(
                payload["warnings"]
                    .as_array()
                    .is_some_and(|warnings| !warnings.is_empty())
            );
        } else {
            let payload: serde_json::Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(payload["code"], "MARKET_DATA_STALE");
        }
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}
