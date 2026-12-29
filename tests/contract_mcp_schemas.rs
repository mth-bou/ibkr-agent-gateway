use ibkr_agent_gateway::testing::mcp::{broker_tool_schemas, local_tool_schemas};

#[test]
fn conditional_schema_errors_identify_the_field_and_allowed_resolutions()
-> Result<(), Box<dyn std::error::Error>> {
    let args = serde_json::json!({
        "contract_ids": ["265598", "8314"], "duration": "1y", "bar_size": "1min"
    });
    let error = ibkr_agent_gateway::testing::mcp::registry::validate_tool_arguments(
        "ibkr_market_correlation",
        &args,
    )
    .err()
    .ok_or("unsupported interval accepted")?;
    assert!(error.message.contains("bar_size"), "{}", error.message);
    assert!(error.message.contains("1d"));
    assert!(!error.message.contains("265598"));
    Ok(())
}

#[test]
fn every_mcp_tool_has_scope_and_valid_schemas() {
    for tool in broker_tool_schemas() {
        assert!(!tool.scope.is_empty());
        assert_eq!(tool.input_schema["type"], "object");
        assert!(jsonschema::validator_for(&tool.input_schema).is_ok());
        assert!(jsonschema::validator_for(&tool.output_schema).is_ok());
    }
}

#[test]
fn mcp_tool_schemas_match_required_scope_contract() {
    let tools = broker_tool_schemas()
        .into_iter()
        .map(|tool| (tool.name, tool.scope, tool.input_schema["required"].clone()))
        .collect::<Vec<_>>();

    assert!(tools.contains(&(
        "ibkr_health".to_string(),
        "ibkr:health:read".to_string(),
        serde_json::json!([])
    )));
    assert!(tools.contains(&(
        "ibkr_accounts_list".to_string(),
        "ibkr:accounts:read".to_string(),
        serde_json::json!([])
    )));
    assert!(tools.contains(&(
        "ibkr_session_renew".to_string(),
        "ibkr:health:read".to_string(),
        serde_json::json!([])
    )));
    assert!(tools.contains(&(
        "ibkr_kill_switch_status".to_string(),
        "ibkr:health:read".to_string(),
        serde_json::json!([])
    )));
    assert!(tools.contains(&(
        "ibkr_account_metadata".to_string(),
        "ibkr:accounts:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_account_summary".to_string(),
        "ibkr:portfolio:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_pnl_daily".to_string(),
        "ibkr:portfolio:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_pnl_realtime".to_string(),
        "ibkr:portfolio:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_positions_list".to_string(),
        "ibkr:positions:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_market_snapshot".to_string(),
        "ibkr:marketdata:read".to_string(),
        serde_json::json!(["contract_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_options_chain".to_string(),
        "ibkr:options:read".to_string(),
        serde_json::json!(["symbol"])
    )));
    assert!(tools.contains(&(
        "ibkr_option_greeks".to_string(),
        "ibkr:options:read".to_string(),
        serde_json::json!(["contract_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_market_depth".to_string(),
        "ibkr:marketdata:depth:read".to_string(),
        serde_json::json!(["contract_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_scanner_run".to_string(),
        "ibkr:scanner:read".to_string(),
        serde_json::json!(["scanner_code"])
    )));
    assert!(tools.contains(&(
        "ibkr_news_list".to_string(),
        "ibkr:news:read".to_string(),
        serde_json::json!(["symbol"])
    )));
    assert!(tools.contains(&(
        "ibkr_news_article".to_string(),
        "ibkr:news:read".to_string(),
        serde_json::json!(["article_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_fundamentals_get".to_string(),
        "ibkr:fundamentals:read".to_string(),
        serde_json::json!(["symbol"])
    )));
    assert!(tools.contains(&(
        "ibkr_market_session".to_string(),
        "ibkr:calendar:read".to_string(),
        serde_json::json!(["exchange"])
    )));
    assert!(tools.contains(&(
        "ibkr_market_holidays".to_string(),
        "ibkr:calendar:read".to_string(),
        serde_json::json!(["exchange"])
    )));
    assert!(tools.contains(&(
        "ibkr_currency_rate".to_string(),
        "ibkr:currency:read".to_string(),
        serde_json::json!(["base", "quote"])
    )));
    assert!(tools.contains(&(
        "ibkr_transfer_history".to_string(),
        "ibkr:transfers:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_order_status".to_string(),
        "ibkr:orders:read".to_string(),
        serde_json::json!(["account_id", "broker_order_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_orders_history".to_string(),
        "ibkr:orders:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_limits_status".to_string(),
        "ibkr:risk:read".to_string(),
        serde_json::json!(["account_id"])
    )));
    assert!(tools.contains(&(
        "ibkr_audit_tail".to_string(),
        "ibkr:audit:read".to_string(),
        serde_json::json!([])
    )));
    assert!(tools.contains(&(
        "ibkr_audit_export".to_string(),
        "ibkr:audit:export".to_string(),
        serde_json::json!([])
    )));
}

#[test]
fn mcp_local_write_schemas_match_current_contract() {
    let tools = local_tool_schemas()
        .into_iter()
        .map(|tool| (tool.name, tool.scope, tool.input_schema["required"].clone()))
        .collect::<Vec<_>>();

    assert!(tools.contains(&(
        "ibkr_order_preview".to_string(),
        "ibkr:orders:preview".to_string(),
        serde_json::json!([
            "account_id",
            "symbol",
            "side",
            "quantity",
            "order_type",
            "time_in_force"
        ])
    )));
    assert!(tools.contains(&(
        "ibkr_bracket_order_preview".to_string(),
        "ibkr:orders:preview".to_string(),
        serde_json::json!([
            "account_id",
            "symbol",
            "side",
            "quantity",
            "entry_limit_price",
            "take_profit_limit_price",
            "stop_loss_stop_price"
        ])
    )));
    assert!(tools.contains(&(
        "ibkr_paper_order_submit".to_string(),
        "ibkr:orders:paper:submit".to_string(),
        serde_json::json!(["account_id", "approval_id", "idempotency_key"])
    )));
    assert!(tools.contains(&(
        "ibkr_paper_order_cancel".to_string(),
        "ibkr:orders:paper:cancel".to_string(),
        serde_json::json!(["account_id", "broker_order_id", "idempotency_key"])
    )));
    assert!(tools.contains(&(
        "ibkr_paper_order_modify".to_string(),
        "ibkr:orders:paper:modify".to_string(),
        serde_json::json!(["account_id", "broker_order_id", "idempotency_key"])
    )));
    assert!(tools.contains(&(
        "ibkr_paper_bracket_order_submit".to_string(),
        "ibkr:orders:paper:submit".to_string(),
        serde_json::json!([
            "account_id",
            "parent_approval_id",
            "take_profit_approval_id",
            "stop_loss_approval_id",
            "idempotency_key"
        ])
    )));
    assert!(tools.contains(&(
        "ibkr_live_order_submit".to_string(),
        "ibkr:orders:live:submit".to_string(),
        serde_json::json!(["account_id", "approval_id", "preview_id", "idempotency_key"])
    )));
    assert!(tools.contains(&(
        "ibkr_live_order_cancel".to_string(),
        "ibkr:orders:live:cancel".to_string(),
        serde_json::json!(["account_id", "broker_order_id", "idempotency_key"])
    )));
    assert!(tools.contains(&(
        "ibkr_live_order_modify".to_string(),
        "ibkr:orders:live:modify".to_string(),
        serde_json::json!([
            "account_id",
            "broker_order_id",
            "approval_id",
            "preview_id",
            "idempotency_key"
        ])
    )));
    assert!(tools.contains(&(
        "ibkr_live_bracket_order_submit".to_string(),
        "ibkr:orders:live:submit".to_string(),
        serde_json::json!([
            "account_id",
            "parent_approval_id",
            "take_profit_approval_id",
            "stop_loss_approval_id",
            "idempotency_key"
        ])
    )));
    assert!(tools.contains(&(
        "ibkr_approvals_create".to_string(),
        "ibkr:approvals:create".to_string(),
        serde_json::json!(["account_id", "preview_id"])
    )));
}

fn sample_argument(key: &str) -> serde_json::Value {
    use serde_json::json;
    match key {
        "contract_id" | "benchmark_contract_id" => json!("265598"),
        "period" => json!("1M"),
        "include_series" => json!(true),
        "days" => json!(30),
        "alert_above_pct" => json!("10"),
        "contract_ids" => json!(["265598", "8314"]),
        "shock_pct" => json!("-10"),
        "previous" => json!({"account_id":"example","positions":[]}),
        "targets" => json!([{"contract_id":"265598","currency":"USD","target_pct":"100"}]),
        "positions" => {
            json!([{"contract_id":"700001","quantity":"1","multiplier":"100","currency":"USD"}])
        }
        "items" => json!([{"contract_id":"265598","above":"210"}]),
        "duration" => json!("1m"),
        "bar_size" => json!("1d"),
        "side" => json!("buy"),
        "quantity" => json!("1.5"),
        "order_type" => json!("limit"),
        "time_in_force" => json!("day"),
        "currency" | "base" | "quote" => json!("USD"),
        "ttl_seconds" | "limit" => json!(100),
        "approval_id"
        | "preview_id"
        | "parent_approval_id"
        | "take_profit_approval_id"
        | "stop_loss_approval_id" => json!("00000000-0000-4000-8000-000000000001"),
        "entry_limit_price"
        | "take_profit_limit_price"
        | "stop_loss_stop_price"
        | "limit_price"
        | "stop_price"
        | "trailing_amount"
        | "trailing_percent" => json!("100"),
        "from" | "to" => json!("2026-01-01T00:00:00Z"),
        "status" => json!("open"),
        _ => json!("example"),
    }
}

#[test]
fn every_tool_accepts_its_documented_arguments_and_rejects_malformed_calls()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{Map, Value, json};
    for tool in local_tool_schemas() {
        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&tool.input_schema)?;
        let required = tool.input_schema["required"]
            .as_array()
            .ok_or("required array")?;
        let mut args = required
            .iter()
            .map(|key| {
                let key = key.as_str().unwrap_or_default();
                (key.to_string(), sample_argument(key))
            })
            .collect::<Map<_, _>>();
        // A modify operation also requires at least one changed field.
        if tool.name.ends_with("order_modify") {
            args.insert("quantity".to_string(), json!("2"));
        }
        let valid = Value::Object(args.clone());
        assert!(
            validator.is_valid(&valid),
            "{} rejects valid arguments: {:?}",
            tool.name,
            validator.iter_errors(&valid).collect::<Vec<_>>()
        );
        for key in required {
            let mut missing = args.clone();
            missing.remove(key.as_str().ok_or("required key string")?);
            assert!(
                !validator.is_valid(&Value::Object(missing)),
                "{} accepts missing {key}",
                tool.name
            );
        }
        let mut unexpected = args.clone();
        unexpected.insert("unexpected".to_string(), json!(true));
        assert!(
            !validator.is_valid(&Value::Object(unexpected)),
            "{} accepts unknown property",
            tool.name
        );
        for (key, value) in &args {
            let mut wrong_type = args.clone();
            wrong_type.insert(
                key.clone(),
                if value.is_string() {
                    json!(123)
                } else {
                    json!("123")
                },
            );
            assert!(
                !validator.is_valid(&Value::Object(wrong_type)),
                "{} accepts wrong type for {key}",
                tool.name
            );
        }
    }
    Ok(())
}

#[test]
fn optional_fields_remain_available_to_clients() -> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    let cases = [
        (
            "ibkr_order_preview",
            json!({"account_id":"DU123", "symbol":"AAPL", "side":"buy",
            "quantity":"2", "order_type":"limit", "time_in_force":"day", "currency":"EUR", "limit_price":"100"}),
        ),
        (
            "ibkr_bracket_order_preview",
            json!({"account_id":"DU123", "symbol":"AAPL", "side":"sell",
            "quantity":"2", "entry_limit_price":"100", "take_profit_limit_price":"90", "stop_loss_stop_price":"110", "currency":"EUR"}),
        ),
        (
            "ibkr_orders_history",
            json!({"account_id":"DU123", "from":"2026-01-01T00:00:00Z",
            "to":"2026-02-01T00:00:00Z", "status":"filled", "limit":25}),
        ),
        (
            "ibkr_paper_order_modify",
            json!({"account_id":"DU123", "broker_order_id":"123", "idempotency_key":"modify-1",
            "quantity":"2", "limit_price":"100", "currency":"USD", "time_in_force":"gtc"}),
        ),
    ];
    for (name, arguments) in cases {
        let tool = local_tool_schemas()
            .into_iter()
            .find(|tool| tool.name == name)
            .ok_or("tool")?;
        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&tool.input_schema)?;
        assert!(
            validator.is_valid(&arguments),
            "{name}: {:?}",
            validator.iter_errors(&arguments).collect::<Vec<_>>()
        );
    }
    Ok(())
}

#[test]
fn decimal_strings_enums_and_bounded_integers_are_validated()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    let tools = local_tool_schemas();
    let preview = tools
        .iter()
        .find(|tool| tool.name == "ibkr_order_preview")
        .ok_or("preview")?;
    let validator = jsonschema::validator_for(&preview.input_schema)?;
    let base = json!({"account_id":"DU123", "symbol":"AAPL", "side":"buy", "quantity":"1",
        "order_type":"limit", "time_in_force":"day", "limit_price":"100"});
    for (key, value) in [
        ("quantity", json!("abc")),
        ("quantity", json!(2)),
        ("side", json!("hold")),
        ("order_type", json!("unsupported")),
        ("time_in_force", json!("ioc")),
        ("currency", json!("US")),
    ] {
        let mut invalid = base.clone();
        invalid[key] = value;
        assert!(!validator.is_valid(&invalid), "accepts invalid {key}");
    }
    let mut gtc = base;
    gtc["time_in_force"] = json!("gtc");
    assert!(validator.is_valid(&gtc));
    let audit = tools
        .iter()
        .find(|tool| tool.name == "ibkr_audit_tail")
        .ok_or("audit")?;
    let validator = jsonschema::validator_for(&audit.input_schema)?;
    for value in [json!(-1), json!(1.5), json!(4294967296_u64), json!("10")] {
        assert!(!validator.is_valid(&json!({"limit":value})));
    }
    Ok(())
}

#[test]
fn collection_outputs_require_structured_objects_with_array_data()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    for name in [
        "ibkr_accounts_list",
        "ibkr_positions_list",
        "ibkr_contracts_search",
        "ibkr_historical_bars",
        "ibkr_orders_list",
        "ibkr_executions_list",
    ] {
        let tool = broker_tool_schemas()
            .into_iter()
            .find(|tool| tool.name == name)
            .ok_or("tool")?;
        let validator = jsonschema::validator_for(&tool.output_schema)?;
        assert!(
            validator.is_valid(&json!({"data":[]})),
            "{name} rejects its structured array result"
        );
        assert!(
            !validator.is_valid(&json!({"data":{}})),
            "{name} accepts object data for a collection"
        );
    }
    Ok(())
}

#[test]
fn all_declared_properties_validate_their_wire_types() -> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    for tool in local_tool_schemas() {
        let properties = tool.input_schema["properties"]
            .as_object()
            .ok_or("properties object")?;
        for (key, schema) in properties {
            let validator = jsonschema::options()
                .should_validate_formats(true)
                .build(schema)?;
            assert!(
                validator.is_valid(&sample_argument(key)),
                "{}: invalid example for {key}",
                tool.name
            );
            let wrong_scalar = if schema["type"] == "boolean" {
                json!("true")
            } else {
                json!(true)
            };
            for wrong in [json!(null), json!([]), json!({}), wrong_scalar] {
                assert!(
                    !validator.is_valid(&wrong),
                    "{}: accepts malformed {key}",
                    tool.name
                );
            }
        }
    }
    Ok(())
}

#[test]
fn modifications_require_a_change_and_refuse_conflicting_fields()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{Map, Value, json};
    for tool in local_tool_schemas()
        .into_iter()
        .filter(|tool| tool.name.ends_with("order_modify"))
    {
        let validator = jsonschema::validator_for(&tool.input_schema)?;
        let required = tool.input_schema["required"].as_array().ok_or("required")?;
        let args = required
            .iter()
            .map(|key| {
                let key = key.as_str().unwrap_or_default();
                (key.to_string(), sample_argument(key))
            })
            .collect::<Map<_, _>>();
        assert!(!validator.is_valid(&Value::Object(args.clone())));
        for fields in [
            json!({"stop_price":"100", "trailing_amount":"1"}),
            json!({"stop_price":"100", "trailing_percent":"1"}),
            json!({"trailing_amount":"1", "trailing_percent":"1"}),
        ] {
            let mut conflicting = args.clone();
            conflicting.extend(fields.as_object().ok_or("fields")?.clone());
            assert!(
                !validator.is_valid(&Value::Object(conflicting)),
                "{} accepts conflicting changes",
                tool.name
            );
        }
        for fields in [
            json!({"quantity":"2"}),
            json!({"time_in_force":"gtc"}),
            json!({"stop_price":"100"}),
            json!({"trailing_amount":"1"}),
            json!({"trailing_percent":"1"}),
        ] {
            let mut changed = args.clone();
            changed.extend(fields.as_object().ok_or("fields")?.clone());
            assert!(
                validator.is_valid(&Value::Object(changed)),
                "{} refuses valid change",
                tool.name
            );
        }
    }
    Ok(())
}

#[test]
fn stdio_structured_results_match_the_advertised_output_schemas()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{Value, json};
    use std::io::Write;
    use std::process::{Command, Stdio};
    let root = std::env::temp_dir().join(format!("ibkr-output-schema-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    for file in [
        "accounts_success.json",
        "positions_list.json",
        "contracts_search_stock_etf.json",
        "historical_bars.json",
        "orders_list.json",
        "executions_list.json",
    ] {
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/cpapi")
                .join(file),
            root.join(file),
        )?;
    }
    std::fs::write(root.join("portfolio_snapshot.json"), json!({"account_id":"DU1234567", "nested":[{"access_token":"synthetic-structured-output-secret"}]}).to_string())?;
    let config = root.join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: fake\n  fixture_root: {}\nauth:\n  enabled_scopes: [ibkr:health:read, ibkr:accounts:read, ibkr:positions:read, ibkr:portfolio:read, ibkr:marketdata:read, ibkr:orders:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: TEST_OUTPUT_SCHEMA_AUDIT_KEY\nsafety: {{}}\n",
            root.display(),
            root.join("audit.sqlite3").display()
        ),
    )?;
    let cases = [
        ("ibkr_health", json!({})),
        ("ibkr_accounts_list", json!({})),
        ("ibkr_account_summary", json!({"account_id":"DU1234567"})),
        ("ibkr_portfolio_snapshot", json!({"account_id":"DU1234567"})),
        ("ibkr_positions_list", json!({"account_id":"DU1234567"})),
        ("ibkr_contracts_search", json!({"query":"AAPL"})),
        (
            "ibkr_historical_bars",
            json!({"contract_id":"265598", "duration":"1d", "bar_size":"1min"}),
        ),
        ("ibkr_orders_list", json!({"account_id":"DU1234567"})),
        ("ibkr_executions_list", json!({"account_id":"DU1234567"})),
    ];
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
            "TEST_OUTPUT_SCHEMA_AUDIT_KEY",
            "synthetic-output-schema-key-at-least-32-bytes",
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0", "id":0, "method":"tools/list"})
    )?;
    for (index, (name, arguments)) in cases.iter().enumerate() {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0", "id":index+1, "method":"tools/call", "params":{"name":name, "arguments":arguments}})
        )?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rendered = String::from_utf8(output.stdout)?;
    assert!(!rendered.contains("synthetic-structured-output-secret"));
    let responses = rendered
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(responses.len(), cases.len() + 1);
    let advertised = responses[0]["result"]["tools"].as_array().ok_or("tools")?;
    for (response, (name, _)) in responses[1..].iter().zip(&cases) {
        let tool = advertised
            .iter()
            .find(|tool| tool["name"] == *name)
            .ok_or("advertised tool")?;
        assert_eq!(tool["outputSchema"]["type"], "object");
        let structured = &response["result"]["structuredContent"];
        assert!(
            structured.is_object(),
            "{name} has no structured object: {response}"
        );
        let validator = jsonschema::validator_for(&tool["outputSchema"])?;
        assert!(
            validator.is_valid(structured),
            "{name}: {:?}",
            validator.iter_errors(structured).collect::<Vec<_>>()
        );
        let legacy: Value = serde_json::from_str(
            response["result"]["content"][0]["text"]
                .as_str()
                .ok_or("legacy text")?,
        )?;
        assert_eq!(structured["data"], legacy, "{name} changed legacy output");
        assert!(!validator.is_valid(&json!({})), "{name} must require data");
    }
    assert_eq!(
        responses[3]["result"]["structuredContent"]["data"]["nested"][0]["access_token"],
        "[REDACTED]"
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}
