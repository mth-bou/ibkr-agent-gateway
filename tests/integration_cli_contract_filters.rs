use serde_json::{Value, json};
use std::process::{Command, Output};

#[test]
fn cli_demo_works_outside_the_repository_and_respects_explicit_fixture_roots()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("ibkr-demo-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let resolve = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .current_dir(&root)
            .env("TMPDIR", &root)
            .env("TEMP", &root)
            .env("TMP", &root)
            .env(
                "TEST_DEMO_KEY",
                "synthetic-offline-demo-audit-key-at-least-32-bytes",
            )
            .args(flags)
            .args(["--json", "contracts", "resolve", "AAPL"])
            .output()
    };
    let configure = |fixture_root: &str| {
        std::fs::write(
            root.join("config.yaml"),
            format!(
                "broker:\n  backend: fake\n{fixture_root}auth:\n  enabled_scopes: [ibkr:marketdata:read]\naudit:\n  sqlite_path: audit.sqlite3\n  hmac_secret_env: TEST_DEMO_KEY\n"
            ),
        )
    };
    let with_config = ["--config", "config.yaml"];
    for flags in [&[][..], &with_config[..]] {
        if !flags.is_empty() {
            // A look-alike checkout below the working directory must not shadow the demo.
            let shadow = root.join("tests/fixtures/cpapi");
            std::fs::create_dir_all(&shadow)?;
            std::fs::write(shadow.join("contracts_search_stock_etf.json"), "invalid")?;
            configure("")?;
        }
        let output = resolve(flags)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout)?["contract_id"],
            "265598"
        );
    }

    configure("  fixture_root: fixtures\n")?;
    for (contents, code) in [
        (None, "BROKER_BACKEND_UNAVAILABLE"),
        (Some("invalid"), "BROKER_RESPONSE_INVALID"),
    ] {
        if let Some(contents) = contents {
            std::fs::create_dir(root.join("fixtures"))?;
            std::fs::write(
                root.join("fixtures/contracts_search_stock_etf.json"),
                contents,
            )?;
        }
        let output = resolve(&with_config)?;
        assert!(!output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stderr)?["code"],
            code
        );
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn cli_contract_filters_narrow_candidates_before_unique_resolution()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("ibkr-contract-filters-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    let candidates = json!([
        {"contract_id":"111", "symbol":"ABC", "description":"US stock SMART", "asset_class":"stock", "currency":"USD", "exchange":"SMART", "is_unique_match":false},
        {"contract_id":"222", "symbol":"ABC", "description":"EUR stock EBS", "asset_class":"stock", "currency":"EUR", "exchange":"EBS", "is_unique_match":false},
        {"contract_id":"333", "symbol":"ABC", "description":"US ETF SMART", "asset_class":"etf", "currency":"USD", "exchange":"SMART", "is_unique_match":false},
        {"contract_id":"444", "symbol":"ABC", "description":"US stock NYSE", "asset_class":"stock", "currency":"USD", "exchange":"NYSE", "is_unique_match":false}
    ]);
    std::fs::write(
        root.join("contracts_ambiguous.json"),
        candidates.to_string(),
    )?;
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/cpapi/contracts_search_stock_etf.json"),
        root.join("contracts_search_stock_etf.json"),
    )?;
    let config = root.join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: fake\n  fixture_root: {}\nauth:\n  enabled_scopes: [ibkr:health:read, ibkr:marketdata:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: TEST_CONTRACT_FILTER_KEY\nsafety: {{}}\n",
            root.display(),
            root.join("audit.sqlite3").display()
        ),
    )?;
    let invoke = |args: &[&str]| -> Result<Output, std::io::Error> {
        Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .args([
                "--config",
                config.to_str().unwrap_or_default(),
                "--json",
                "contracts",
            ])
            .args(args)
            .env(
                "TEST_CONTRACT_FILTER_KEY",
                "synthetic-contract-filter-audit-key-at-least-32-bytes",
            )
            .output()
    };
    for (args, ids) in [
        (vec!["search", "AMBIG"], vec!["111", "222", "333", "444"]),
        (
            vec!["search", "AMBIG", "--currency", "usd"],
            vec!["111", "333", "444"],
        ),
        (
            vec!["search", "AMBIG", "--exchange", "smart"],
            vec!["111", "333"],
        ),
        (vec!["search", "AMBIG", "--asset-class", "ETF"], vec!["333"]),
        (
            vec![
                "search",
                "AMBIG",
                "--asset-class",
                "stock",
                "--currency",
                "uSd",
                "--exchange",
                "nySe",
            ],
            vec!["444"],
        ),
        (vec!["search", "AMBIG", "--currency", "GBP"], vec![]),
    ] {
        let output = invoke(&args)?;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout)?;
        assert_eq!(
            rows.iter()
                .filter_map(|row| row["contract_id"].as_str())
                .collect::<Vec<_>>(),
            ids,
            "{args:?}"
        );
    }
    for (args, id) in [
        (vec!["resolve", "AMBIG", "--asset-class", "etf"], "333"),
        (vec!["resolve", "AMBIG", "--currency", "eur"], "222"),
        (
            vec![
                "resolve",
                "AMBIG",
                "--asset-class",
                "stock",
                "--currency",
                "USD",
                "--exchange",
                "nyse",
            ],
            "444",
        ),
        (vec!["resolve", "AAPL"], "265598"),
    ] {
        let output = invoke(&args)?;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let resolved: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(resolved["contract_id"], id);
    }
    for (args, code) in [
        (vec!["resolve", "AMBIG"], "INPUT_AMBIGUOUS_CONTRACT"),
        (
            vec![
                "resolve",
                "AMBIG",
                "--asset-class",
                "stock",
                "--currency",
                "usd",
            ],
            "INPUT_AMBIGUOUS_CONTRACT",
        ),
        (
            vec!["resolve", "AMBIG", "--currency", "GBP"],
            "INPUT_INVALID_CONTRACT",
        ),
    ] {
        let output = invoke(&args)?;
        assert!(!output.status.success(), "{args:?}");
        let error: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], code, "{args:?}");
    }
    for args in [
        vec!["search", "AMBIG", "--asset-class", "option"],
        vec!["resolve", "AMBIG", "--currency", "US"],
        vec!["search", "AMBIG", "--exchange", ""],
    ] {
        let output = invoke(&args)?;
        assert_eq!(
            output.status.code(),
            Some(2),
            "invalid filter accepted: {args:?}"
        );
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}
