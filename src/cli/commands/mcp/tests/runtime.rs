use super::*;

#[tokio::test]
async fn every_read_route_returns_its_broker_fixture_and_correlated_audit()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    for (name, args, fixture) in [
        (
            "ibkr_backend_status",
            json!({}),
            "session_status_usable.json",
        ),
        (
            "ibkr_session_requirements",
            json!({}),
            "session_status_usable.json",
        ),
        ("ibkr_session_renew", json!({}), "tickle_success.json"),
        ("ibkr_accounts_list", json!({}), "accounts_success.json"),
        (
            "ibkr_account_metadata",
            json!({"account_id":"DU1234567"}),
            "account_metadata.json",
        ),
        (
            "ibkr_account_summary",
            json!({"account_id":"DU1234567"}),
            "portfolio_snapshot.json",
        ),
        (
            "ibkr_pnl_daily",
            json!({"account_id":"DU1234567"}),
            "pnl_daily.json",
        ),
        (
            "ibkr_pnl_realtime",
            json!({"account_id":"DU1234567"}),
            "pnl_realtime.json",
        ),
        (
            "ibkr_positions_list",
            json!({"account_id":"DU1234567"}),
            "positions_list.json",
        ),
        (
            "ibkr_portfolio_snapshot",
            json!({"account_id":"DU1234567"}),
            "portfolio_snapshot.json",
        ),
        (
            "ibkr_contracts_search",
            json!({"query":"AAPL"}),
            "contracts_search_stock_etf.json",
        ),
        (
            "ibkr_market_snapshot",
            json!({"contract_id":"265598"}),
            "market_snapshot_live.json",
        ),
        (
            "ibkr_historical_bars",
            json!({"contract_id":"265598","duration":"1d","bar_size":"1min"}),
            "historical_bars.json",
        ),
        (
            "ibkr_options_chain",
            json!({"symbol":"AAPL"}),
            "options_chain.json",
        ),
        (
            "ibkr_option_greeks",
            json!({"contract_id":"265598"}),
            "option_greeks.json",
        ),
        (
            "ibkr_market_depth",
            json!({"contract_id":"265598"}),
            "market_depth.json",
        ),
        (
            "ibkr_scanner_run",
            json!({"scanner_code":"TOP_PERC_GAIN"}),
            "scanner_run.json",
        ),
        ("ibkr_news_list", json!({"symbol":"AAPL"}), "news_list.json"),
        (
            "ibkr_news_article",
            json!({"article_id":"news-1"}),
            "news_article.json",
        ),
        (
            "ibkr_fundamentals_get",
            json!({"symbol":"AAPL"}),
            "fundamentals_get.json",
        ),
        (
            "ibkr_market_session",
            json!({"exchange":"NYSE"}),
            "market_session.json",
        ),
        (
            "ibkr_market_holidays",
            json!({"exchange":"NYSE"}),
            "market_holidays.json",
        ),
        (
            "ibkr_currency_rate",
            json!({"base":"EUR","quote":"USD"}),
            "currency_rate.json",
        ),
        (
            "ibkr_transfer_history",
            json!({"account_id":"DU1234567"}),
            "transfer_history.json",
        ),
        (
            "ibkr_orders_list",
            json!({"account_id":"DU1234567"}),
            "orders_list.json",
        ),
        (
            "ibkr_order_status",
            json!({"account_id":"DU1234567","broker_order_id":"123"}),
            "order_status.json",
        ),
        (
            "ibkr_executions_list",
            json!({"account_id":"DU1234567"}),
            "executions_list.json",
        ),
    ] {
        let response = harness.call(name, args).await?;
        assert_eq!(response["result"]["isError"], false, "{name}: {response}");
        let expected: Value = serde_json::from_str(&std::fs::read_to_string(
            std::path::Path::new("tests/fixtures/cpapi").join(fixture),
        )?)?;
        assert_eq!(
            response["result"]["structuredContent"]["data"], expected,
            "{name}"
        );
        let tail = harness
            .audit
            .tail_verified(AuditTailRequest::new(2))
            .await?;
        assert_eq!(tail.events.len(), 2);
        assert_eq!(tail.events[0].event.tool_name.as_deref(), Some(name));
        assert_eq!(
            tail.events[0].event.result_status,
            AuditResultStatus::Completed
        );
        assert_eq!(
            tail.events[0].event.request_id,
            tail.events[1].event.request_id
        );
    }
    let resolved = harness
        .call("ibkr_contract_resolve", json!({"symbol":"AAPL"}))
        .await?;
    assert_eq!(
        resolved["result"]["structuredContent"]["data"]["contract_id"],
        "265598"
    );
    let gate = harness.call("ibkr_kill_switch_status", json!({})).await?;
    assert_eq!(
        gate["result"]["structuredContent"]["data"]["state"],
        "closed"
    );
    let history=harness.call("ibkr_orders_history",json!({"account_id":"DU1234567","from":"2026-05-01T00:00:00Z","to":"2026-06-01T00:00:00Z","status":"filled","limit":1})).await?;
    assert_eq!(history["result"]["isError"], false);
    assert_eq!(
        history["result"]["structuredContent"]["data"]["orders"][0]["status"],
        "filled"
    );
    for tool in ["ibkr_audit_tail", "ibkr_audit_export"] {
        let response = harness.call(tool, json!({"limit":3})).await?;
        assert_eq!(response["result"]["isError"], false, "{tool}: {response}");
    }
    let limits = harness
        .call("ibkr_limits_status", json!({"account_id":"DU1234567"}))
        .await?;
    let data = &limits["result"]["structuredContent"]["data"];
    assert_eq!(data["remaining_window_orders"], 10);
    assert_eq!(data["remaining_session_orders"], 100);
    assert_eq!(data["remaining_session_notional"]["amount"], "1000000");
    Ok(())
}

#[tokio::test]
async fn discovery_describes_effects_for_every_tool_including_the_demo()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = Harness::new().await?;
    harness.live.enabled = true;
    let mut runtime = harness.tools();
    runtime.enable_paper_simulation = true;
    let response = handle_stdio_request(
        &runtime,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await
    .ok_or("missing tools")?;
    let tools = response["result"]["tools"].as_array().ok_or("tools")?;
    for tool in tools {
        let description = tool["description"].as_str().ok_or("missing description")?;
        assert!(!description.is_empty() && !description.starts_with("Unclassified"));
        let annotations = &tool["annotations"];
        assert!(annotations["scope"].is_string());
        for hint in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(annotations[hint].is_boolean(), "{} {hint}", tool["name"]);
        }
    }
    for (name, read_only, destructive, open_world) in [
        ("ibkr_health", true, false, false),
        ("ibkr_accounts_list", true, false, true),
        ("ibkr_session_renew", false, false, true),
        ("ibkr_order_preview", false, false, true),
        ("ibkr_approvals_create", false, false, false),
        (PAPER_ORDER_SIMULATE_TOOL, true, false, false),
        ("ibkr_paper_order_submit", false, true, true),
        ("ibkr_paper_bracket_order_submit", false, true, false),
        ("ibkr_live_order_cancel", false, true, true),
        ("ibkr_live_order_modify", false, true, true),
        ("ibkr_live_order_submit", false, true, true),
        ("ibkr_live_bracket_order_submit", false, true, true),
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .ok_or("missing tool")?;
        let hints = &tool["annotations"];
        assert_eq!(hints["readOnlyHint"], read_only, "{name}");
        assert_eq!(hints["destructiveHint"], destructive, "{name}");
        assert_eq!(hints["idempotentHint"], read_only, "{name}");
        assert_eq!(hints["openWorldHint"], open_world, "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn restricted_analytics_enforce_scopes_in_discovery_and_direct_calls()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::auth::{ORDERS_PREVIEW, PORTFOLIO_READ};
    let mut harness = Harness::new().await?;
    harness.scopes = ScopeSet::local_with_preview([PORTFOLIO_READ, ORDERS_PREVIEW])?;
    let response = handle_stdio_request(
        &harness.tools(),
        &json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}),
    )
    .await
    .ok_or("missing tools/list")?;
    let tools = response["result"]["tools"]
        .as_array()
        .ok_or("missing tools")?;
    let performance = tools
        .iter()
        .find(|t| t["name"] == "ibkr_portfolio_performance")
        .ok_or("missing performance")?;
    let properties = &performance["inputSchema"]["properties"];
    assert!(properties.get("account_id").is_some());
    assert!(properties.get("benchmark_contract_id").is_none());
    for (name, args) in [
        (
            "ibkr_order_impact",
            json!({"account_id":"DU1234567","preview_id":"0197a413-1142-7f10-8f02-d111ac494103"}),
        ),
        (
            "ibkr_transactions_history",
            json!({"account_id":"DU1234567","contract_id":"265598","currency":"USD"}),
        ),
        ("ibkr_portfolio_exposure", json!({"account_id":"DU1234567"})),
        ("ibkr_market_snapshots", json!({"contract_ids":["265598"]})),
        (
            "ibkr_portfolio_performance",
            json!({"account_id":"DU1234567","benchmark_contract_id":"265598"}),
        ),
    ] {
        if name != "ibkr_portfolio_performance" {
            assert!(tools.iter().all(|t| t["name"] != name), "{name}");
        }
        let denied = harness.call(name, args).await?;
        assert_eq!(denied["error"]["code"], -32000, "{name}: {denied}");
    }
    Ok(())
}

#[tokio::test]
async fn transport_descriptions_use_the_same_scopes_and_order_as_discovery()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::{
        auth::ACCOUNTS_READ,
        mcp::server::{http_summary, stdio_summary},
    };
    let mut harness = Harness::new().await?;
    harness.scopes = ScopeSet::read_only([ACCOUNTS_READ])?;
    harness.remote.allowed_scopes = vec![ACCOUNTS_READ.to_string()];
    let response = handle_stdio_request(
        &harness.tools(),
        &json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}),
    )
    .await
    .ok_or("missing tools/list")?;
    let listed = response["result"]["tools"]
        .as_array()
        .ok_or("missing tools")?
        .iter()
        .map(|tool| &tool["name"])
        .collect::<Vec<_>>();
    assert_eq!(listed.len(), 2);
    for summary in [
        stdio_summary(&harness.scopes, harness.tools().capabilities()),
        http_summary(&harness.remote, harness.tools().capabilities())?,
    ] {
        assert_eq!(json!(summary.tools), json!(listed));
        assert!(summary.status.contains(" 2 "));
    }
    assert!(
        http_summary(&harness.remote, harness.tools().capabilities())?
            .status
            .contains("OAuth scopes")
    );
    Ok(())
}

#[tokio::test]
async fn serve_options_reject_unsafe_modes_and_keep_descriptions_side_effect_free()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = Harness::new().await?;
    let options = |transport, describe, enable_remote_mcp, open_live_kill_switch| McpServeOptions {
        transport,
        describe,
        enable_remote_mcp,
        bind: "127.0.0.1:0",
        remote_mcp_config: &harness.remote,
        json: true,
        live_reconciler_interval_seconds: 5,
        open_live_kill_switch,
        live_limit_policy: Some(&harness.policy),
        paper_writer: &LocalCandidatePaperWriter,
        paper_trading_config: &harness.paper,
        simulate_paper_groups: false,
        enable_paper_simulation: false,
    };
    for (transport, enable_remote, open, code) in [
        ("unsupported", false, false, ErrorCode::ConfigInvalid),
        ("http", false, false, ErrorCode::ConfigRemoteMcpForbidden),
        ("stdio", false, true, ErrorCode::ConfigInvalid),
    ] {
        let error = serve(
            &harness.backend,
            &harness.audit,
            &harness.scopes,
            &harness.live,
            &LocalCandidateLiveWriter,
            options(transport, false, enable_remote, open),
        )
        .await
        .err()
        .ok_or("unsafe mode accepted")?;
        assert_eq!(error.code, code);
    }
    for transport in ["http", "stdio"] {
        serve(
            &harness.backend,
            &harness.audit,
            &harness.scopes,
            &harness.live,
            &LocalCandidateLiveWriter,
            options(transport, true, true, true),
        )
        .await?;
    }
    assert!(!harness.audit.live_kill_switch().await?.is_open());
    harness.remote.enabled = false;
    let options = McpServeOptions {
        transport: "http",
        describe: false,
        enable_remote_mcp: true,
        bind: "127.0.0.1:0",
        remote_mcp_config: &harness.remote,
        json: false,
        live_reconciler_interval_seconds: 5,
        open_live_kill_switch: false,
        live_limit_policy: Some(&harness.policy),
        paper_writer: &LocalCandidatePaperWriter,
        paper_trading_config: &harness.paper,
        simulate_paper_groups: false,
        enable_paper_simulation: false,
    };
    let error = serve(
        &harness.backend,
        &harness.audit,
        &harness.scopes,
        &harness.live,
        &LocalCandidateLiveWriter,
        options,
    )
    .await
    .err()
    .ok_or("disabled remote mode accepted")?;
    assert_eq!(error.code, ErrorCode::ConfigRemoteMcpForbidden);
    Ok(())
}

#[tokio::test]
async fn stdio_burst_can_use_the_connection_held_by_maintenance()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let runtime = harness.tools();
    let lease = harness.audit.test_pool().acquire().await?;
    let mut burst = Vec::new();
    for id in 1..=8 {
        let frame = json!({"jsonrpc":"2.0", "id":id, "method":"tools/call",
            "params":{"name":"ibkr_health", "arguments":{}}});
        serde_json::to_writer(&mut burst, &frame)?;
        burst.push(b'\n');
    }
    let (mut client, stream) = tokio::io::duplex(burst.len());
    client.write_all(&burst).await?;
    // A full pipe prevents the pending maintenance task from releasing SQLite
    // until the first frame has been read. The call then needs that same lease.
    let maintenance = async move {
        let _ = client.write_all(b"\n").await;
        drop(client);
        drop(lease);
        std::future::pending::<()>().await;
    };
    let mut output = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(3),
        drive_stdio(
            &runtime,
            tokio::io::BufReader::new(stream),
            &mut output,
            maintenance,
        ),
    )
    .await??;

    let responses = serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(responses.len(), 8);
    for (index, response) in responses.iter().enumerate() {
        assert_eq!(response["id"], index + 1);
        assert!(response["result"].is_object(), "{response}");
    }
    assert_eq!(
        harness
            .audit
            .tail_verified(AuditTailRequest::new(32))
            .await?
            .events
            .len(),
        16
    );
    Ok(())
}

async fn exercise_periodic_tasks(
    backend: &dyn IbkrBackend,
    audit: &SqliteAuditWriter,
    status: AuditResultStatus,
) -> Result<(), Box<dyn std::error::Error>> {
    let maintenance = run_periodic_maintenance(backend, audit, Duration::from_secs(5));
    tokio::pin!(maintenance);
    // Poll both interval constructors before moving the virtual clock.
    tokio::select! {
        biased;
        _=&mut maintenance=>return Err("maintenance stopped during initialization".into()),
        _=std::future::ready(())=>{},
    }
    tokio::time::pause();
    tokio::time::advance(BROKER_KEEPALIVE_INTERVAL).await;
    tokio::task::yield_now().await;
    tokio::select! {
        biased;
        _=&mut maintenance=>return Err("maintenance stopped after advancing time".into()),
        _=std::future::ready(())=>{},
    }
    tokio::time::resume();
    let observed = async {
        loop {
            let tail = audit.tail_verified(AuditTailRequest::new(10)).await?;
            if tail.events.iter().any(|row| {
                row.event.event_type
                    == crate::internal::audit::AuditEventType::BackendSessionChecked
                    && row.event.result_status == status
            }) {
                break Ok::<(), GatewayError>(());
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        _=&mut maintenance=>return Err("broker failure stopped periodic maintenance".into()),
        result=tokio::time::timeout(Duration::from_secs(2),observed)=> {
            match result {
                Ok(result)=>result?,
                Err(error)=> {
                    let tail=audit.tail_verified(AuditTailRequest::new(10)).await?;
                    let states=tail.events.iter().map(|row|(row.event.event_type,row.event.result_status)).collect::<Vec<_>>();
                    return Err(format!("waiting for {status:?}: {error}; events: {states:?}").into());
                }
            }
        },
    }
    tokio::select! {
        biased;
        _=&mut maintenance=>return Err("maintenance was not left running".into()),
        _=std::future::ready(())=>{},
    }
    Ok(())
}

#[tokio::test]
async fn paused_time_drives_successful_periodic_keepalive_without_real_sleep()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    exercise_periodic_tasks(
        &harness.backend,
        &harness.audit,
        AuditResultStatus::Completed,
    )
    .await
}

#[tokio::test]
async fn paused_time_keeps_periodic_broker_failures_nonfatal()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let missing = FakeBackend::new(FakeFixtureStore::new(
        "/tmp/synthetic-missing-mcp-keepalive-fixture",
    ));
    exercise_periodic_tasks(&missing, &harness.audit, AuditResultStatus::Failed).await
}

#[tokio::test]
async fn periodic_keepalive_survives_unavailable_reconciliation_storage()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    sqlx_core::query::query("DROP TABLE live_orders_pending")
        .execute(harness.audit.test_pool())
        .await?;
    assert!(
        run_reconciliation_tick(&harness.backend, &harness.audit)
            .await
            .is_err()
    );
    exercise_periodic_tasks(
        &harness.backend,
        &harness.audit,
        AuditResultStatus::Completed,
    )
    .await
}

#[tokio::test]
async fn closed_stdio_reader_stops_dispatch_after_the_first_failed_response()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_health","arguments":{}}});
    let frames = format!("{request}\n{request}\n");
    let (reader, writer) = tokio::io::duplex(128);
    drop(reader);
    let error = drive_stdio(
        &harness.tools(),
        frames.as_bytes(),
        writer,
        std::future::pending(),
    )
    .await
    .err()
    .ok_or("write to closed pipe succeeded")?;
    assert_eq!(error.code, ErrorCode::BrokerBackendUnavailable);
    assert_eq!(
        harness
            .audit
            .tail_verified(AuditTailRequest::new(10))
            .await?
            .events
            .len(),
        2
    );
    Ok(())
}
