use super::super::{
    AuditResultStatus, ScopeSet, handle_stdio_request,
    tests::{Harness, single_preview_args},
};
use super::*;
use crate::internal::mcp::registry;
use crate::internal::{
    domain::{AccountId, CurrencyCode, Money},
    risk::{LiveFrequencyLimit, LiveLimitPolicy, LiveSessionLimit},
};
use rust_decimal::Decimal;

fn successful_data(response: Value) -> Result<Value, Box<dyn std::error::Error>> {
    if response["result"]["isError"] != false {
        return Err(format!("unexpected MCP error: {response}").into());
    }
    Ok(response["result"]["structuredContent"]["data"].clone())
}

#[tokio::test]
async fn paper_simulation_requires_the_local_opt_in_and_both_scopes()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::auth::{ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW};
    use crate::internal::mcp::server::{http_summary, stdio_summary};
    let harness = Harness::new().await?;
    let name = PAPER_ORDER_SIMULATE_TOOL;
    let preview = successful_data(
        harness
            .call("ibkr_order_preview", single_preview_args("DU1234567"))
            .await?,
    )?;
    let args = json!({"preview_id":preview["preview_id"]});
    let denied = harness.call(name, args.clone()).await?;
    assert_eq!(denied["error"]["code"], -32602);
    assert!(registry::find_local_tool_schema(name).is_none());
    assert!(
        !http_summary(&harness.remote, harness.tools().capabilities())?
            .tools
            .iter()
            .any(|tool| tool == name)
    );
    for missing in [ORDERS_PREVIEW, ORDERS_PAPER_SUBMIT] {
        let scopes = ScopeSet::local_with_paper([missing])?;
        assert!(registry::paper_simulation_schema(&scopes, true).is_none());
    }

    let mut runtime = harness.tools();
    runtime.enable_paper_simulation = true;
    let listed = handle_stdio_request(
        &runtime,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await
    .ok_or("missing tools")?;
    let tools = listed["result"]["tools"].as_array().ok_or("tools")?;
    assert_eq!(tools.iter().filter(|tool| tool["name"] == name).count(), 1);
    assert_eq!(
        tools.len(),
        stdio_summary(runtime.scopes, runtime.capabilities())
            .tools
            .len()
    );
    let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":name,"arguments":args}});
    let result = successful_data(
        handle_stdio_request(&runtime, &request)
            .await
            .ok_or("simulation")?,
    )?;
    assert_eq!(result["simulation"], true);
    assert_eq!(result["broker_submitted"], false);
    assert_eq!(result["preview_id"], preview["preview_id"]);
    Ok(())
}

#[tokio::test]
async fn bad_arguments_name_the_schema_field_without_echoing_input()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let mut order = single_preview_args("DU1234567");
    order["quantity"] = json!(987654321);
    for (name, args, expected) in [
        ("ibkr_account_summary", json!({}), "account_id"),
        ("ibkr_order_preview", order, "quantity"),
        ("ibkr_audit_tail", json!({"limit":"private-value"}), "limit"),
        (
            "ibkr_approvals_create",
            json!({"account_id":"DU1234567", "preview_id":"private-value"}),
            "preview_id",
        ),
        (
            "ibkr_health",
            json!({"private-field":"private-value"}),
            "unexpected",
        ),
    ] {
        let response = harness.call(name, args).await?;
        assert_eq!(response["error"]["code"], -32602);
        let message = response["error"]["message"].as_str().ok_or("message")?;
        assert!(message.contains(expected), "{message}");
        for secret in ["987654321", "private-value", "private-field", "DU1234567"] {
            assert!(!response.to_string().contains(secret));
        }
    }
    Ok(())
}

#[tokio::test]
async fn paper_approval_refuses_a_live_preview_for_the_same_account()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::domain::{AccountMode, OrderPreviewId};
    let harness = Harness::new().await?;
    let account = "DU1234567";
    let preview = successful_data(
        harness
            .call("ibkr_order_preview", single_preview_args(account))
            .await?,
    )?;
    assert_eq!(preview["account_mode"], "paper");
    let id = OrderPreviewId::parse(preview["preview_id"].as_str().ok_or("preview")?)?;
    let mut record = harness
        .audit
        .load_order_preview(&id)
        .await?
        .ok_or("stored preview")?;
    record.preview.preview_id = OrderPreviewId::new();
    record.validated_order.preview_id = record.preview.preview_id.clone();
    let refused = harness
        .audit
        .append_order_preview_for_mode(
            &record.preview,
            &record.validated_order,
            AccountMode::Unknown,
        )
        .await
        .err()
        .ok_or("stored unknown mode")?;
    assert_eq!(refused.code, ErrorCode::OrderValidationFailed);
    harness
        .audit
        .append_order_preview_for_mode(&record.preview, &record.validated_order, AccountMode::Live)
        .await?;
    let response = harness
        .call(
            "ibkr_approvals_create",
            json!({
                "account_id":account,"preview_id":record.preview.preview_id
            }),
        )
        .await?;
    assert_eq!(
        response["result"]["_meta"]["code"],
        "APPROVAL_PREVIEW_MISMATCH"
    );
    let count: i64 = sqlx_core::query_scalar::query_scalar("SELECT COUNT(*) FROM approval_records")
        .fetch_one(harness.audit.test_pool())
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn approval_routes_bind_accounts_expiry_and_allow_paper_lifecycle_operations()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::new().await?;
    let preview = successful_data(
        harness
            .call("ibkr_order_preview", single_preview_args("DU1234567"))
            .await?,
    )?;
    let preview_id = crate::internal::domain::OrderPreviewId::parse(
        preview["preview_id"].as_str().ok_or("preview")?,
    )?;
    let mismatch = harness
        .call(
            "ibkr_approvals_create",
            json!({"account_id":"DU7654321","preview_id":preview_id.as_uuid().to_string()}),
        )
        .await?;
    assert_eq!(mismatch["result"]["isError"], true);
    assert!(
        mismatch["result"]["content"][0]["text"]
            .as_str()
            .ok_or("text")?
            .contains("ApprovalPreviewMismatch")
    );
    let approval=successful_data(harness.call("ibkr_approvals_create",json!({"account_id":"DU1234567","preview_id":preview_id.as_uuid().to_string(),"ttl_seconds":600})).await?)?;
    assert_eq!(approval["approved_by"], "runtime-regression");
    let submitted=successful_data(harness.call("ibkr_paper_order_submit",json!({"account_id":"DU1234567","approval_id":approval["approval_id"],"idempotency_key":"regression-paper-submit"})).await?)?;
    assert_eq!(submitted["broker_order_id"], "paper-order-local");
    let modified=successful_data(harness.call("ibkr_paper_order_modify",json!({"account_id":"DU1234567","broker_order_id":"123","idempotency_key":"regression-paper-modify","quantity":"2"})).await?)?;
    assert_eq!(modified["broker_order_id"], "123");
    let cancelled=successful_data(harness.call("ibkr_paper_order_cancel",json!({"account_id":"DU1234567","broker_order_id":"123","idempotency_key":"regression-paper-cancel"})).await?)?;
    assert_eq!(cancelled["broker_order_id"], "123");
    let mut expired = harness
        .audit
        .load_order_preview(&preview_id)
        .await?
        .ok_or("stored preview")?;
    expired.preview.preview_id = crate::internal::domain::OrderPreviewId::new();
    expired.validated_order.preview_id = expired.preview.preview_id.clone();
    expired.preview.expires_at = OffsetDateTime::now_utc() - time::Duration::seconds(1);
    expired.validated_order.expires_at = expired.preview.expires_at;
    harness
        .audit
        .append_order_preview(&expired.preview, &expired.validated_order)
        .await?;
    let response=harness.call("ibkr_approvals_create",json!({"account_id":"DU1234567","preview_id":expired.preview.preview_id.as_uuid().to_string()})).await?;
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .ok_or("text")?
            .contains("expired")
    );
    Ok(())
}

#[tokio::test]
async fn grouped_and_live_dispatch_preserve_explicit_modes_and_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = Harness::new().await?;
    let group = successful_data(
        harness
            .call(
                "ibkr_bracket_order_preview",
                json!({"account_id":"DU1234567","symbol":"AAPL","side":"buy","quantity":"1",
        "entry_limit_price":"100","take_profit_limit_price":"110","stop_loss_stop_price":"90"}),
            )
            .await?,
    )?;
    let mut approvals = Vec::new();
    for leg in ["parent", "take_profit", "stop_loss"] {
        approvals.push(
            successful_data(
                harness
                    .call(
                        "ibkr_approvals_create",
                        json!({"account_id":"DU1234567","preview_id":group[leg]["preview_id"]}),
                    )
                    .await?,
            )?["approval_id"]
                .clone(),
        );
    }
    let args = json!({"account_id":"DU1234567","parent_approval_id":approvals[0],"take_profit_approval_id":approvals[1],"stop_loss_approval_id":approvals[2],"idempotency_key":"regression-bracket"});
    let mut broker_mode = harness.tools();
    broker_mode.simulate_paper_groups = false;
    assert_eq!(
        execute_tool(&broker_mode, "ibkr_paper_bracket_order_submit", &args)
            .await
            .err()
            .ok_or("native bracket accepted")?
            .code,
        ErrorCode::BrokerCapabilityUnavailable
    );
    harness.paper.enabled = false;
    assert_eq!(
        execute_tool(&harness.tools(), "ibkr_paper_bracket_order_submit", &args)
            .await
            .err()
            .ok_or("disabled paper accepted")?
            .code,
        ErrorCode::PaperTradingDisabled
    );
    harness.paper.enabled = true;
    let mut wrong_account = args.clone();
    wrong_account["account_id"] = json!("DU9999999");
    assert_eq!(
        execute_tool(
            &harness.tools(),
            "ibkr_paper_bracket_order_submit",
            &wrong_account
        )
        .await
        .err()
        .ok_or("unlisted paper account accepted")?
        .code,
        ErrorCode::PaperTradingDisabled
    );
    let submitted = successful_data(
        harness
            .call("ibkr_paper_bracket_order_submit", args)
            .await?,
    )?;
    assert_eq!(
        submitted["broker_order_ids"]
            .as_array()
            .ok_or("legs")?
            .len(),
        3
    );
    // Disabled live config is still consulted after the shared dispatcher has built its policy context.
    let missing = crate::internal::approval::ApprovalId::new()
        .as_uuid()
        .to_string();
    let preview = crate::internal::domain::OrderPreviewId::new()
        .as_uuid()
        .to_string();
    for (name, args) in [
        (
            "ibkr_live_order_submit",
            json!({"account_id":"U1234567","approval_id":missing,"preview_id":preview,"idempotency_key":"missing-live-submit"}),
        ),
        (
            "ibkr_live_order_modify",
            json!({"account_id":"U1234567","approval_id":missing,"preview_id":preview,"broker_order_id":"123","quantity":"1","idempotency_key":"missing-live-modify"}),
        ),
        (
            "ibkr_live_order_cancel",
            json!({"account_id":"U1234567","broker_order_id":"123","idempotency_key":"disabled-live-cancel"}),
        ),
        (
            "ibkr_live_bracket_order_submit",
            json!({"account_id":"U1234567","parent_approval_id":missing,"take_profit_approval_id":missing,"stop_loss_approval_id":missing,"idempotency_key":"missing-live-bracket"}),
        ),
    ] {
        let response = harness.call(name, args).await?;
        assert_eq!(response["result"]["isError"], true, "{name}: {response}");
        let tail = harness
            .audit
            .tail_verified(AuditTailRequest::new(2))
            .await?;
        assert_eq!(tail.events[0].event.tool_name.as_deref(), Some(name));
        assert_ne!(
            tail.events[0].event.result_status,
            AuditResultStatus::Completed
        );
    }
    assert!(harness.audit.pending_live_orders().await?.is_empty());
    assert_eq!(
        execute_tool(&harness.tools(), "synthetic_unregistered_tool", &json!({}))
            .await
            .err()
            .ok_or("unknown dispatch accepted")?
            .code,
        ErrorCode::ReadonlyWriteForbidden
    );
    Ok(())
}

#[test]
fn history_parsing_bounds_filters_and_limits_subtract_only_matching_currency()
-> Result<(), Box<dyn std::error::Error>> {
    for (status, expected) in [
        ("open", ReadOnlyOrderStatus::Open),
        ("filled", ReadOnlyOrderStatus::Filled),
        ("cancelled", ReadOnlyOrderStatus::Cancelled),
        ("canceled", ReadOnlyOrderStatus::Cancelled),
        ("unknown", ReadOnlyOrderStatus::Unknown),
    ] {
        let request = parse_orders_history_request(
            &json!({"account_id":"DU1234567","status":status,"from":"2026-01-01T00:00:00Z","to":"2026-02-01T00:00:00Z","limit":900}),
        )?;
        assert_eq!(request.status, Some(expected));
        assert_eq!(request.limit, 500);
        assert!(request.from < request.to);
    }
    assert_eq!(
        parse_orders_history_request(&json!({"account_id":"DU1234567","limit":0}))?.limit,
        1
    );
    assert_eq!(
        parse_orders_history_request(&json!({"account_id":"DU1234567"}))?.limit,
        100
    );
    assert!(
        parse_orders_history_request(&json!({"account_id":"DU1234567","status":"invented"}))
            .is_err()
    );
    assert!(
        parse_orders_history_request(&json!({"account_id":"DU1234567","from":"invalid"})).is_err()
    );
    assert!(parse_orders_history_request(&json!({"account_id":""})).is_err());
    assert_eq!(
        parse_contract_id("")
            .err()
            .ok_or("empty contract accepted")?
            .code,
        ErrorCode::InputInvalidContract
    );
    let account = AccountId::from_static("U1234567");
    let mut policy = LiveLimitPolicy::default();
    let empty = build_limits_status(
        account.clone(),
        &policy,
        crate::internal::audit::LiveRateCounts::default(),
    )?;
    assert!(empty.remaining_window_orders.is_none());
    assert!(empty.remaining_session_notional.is_none());
    let usd = CurrencyCode::new("USD").ok_or("USD")?;
    policy.frequency_limit = Some(LiveFrequencyLimit {
        max_orders: 3,
        window_seconds: 60,
    });
    policy.session_limit = Some(LiveSessionLimit {
        reset_daily_utc: false,
        max_orders_per_session: 5,
        max_session_notional: Some(Money {
            amount: Decimal::from(100),
            currency: usd.clone(),
        }),
    });
    let counts = crate::internal::audit::LiveRateCounts {
        submitted_in_window: 10,
        submitted_in_session: 2,
        session_notional: Some(Money {
            amount: Decimal::from(25),
            currency: usd.clone(),
        }),
    };
    let status = build_limits_status(account.clone(), &policy, counts.clone())?;
    assert_eq!(status.remaining_window_orders, Some(0));
    assert_eq!(status.remaining_session_orders, Some(3));
    assert_eq!(
        status.remaining_session_notional.ok_or("remaining")?.amount,
        Decimal::from(75)
    );
    let mut mismatch = counts;
    mismatch
        .session_notional
        .as_mut()
        .ok_or("notional")?
        .currency = CurrencyCode::new("EUR").ok_or("EUR")?;
    assert!(
        build_limits_status(account.clone(), &policy, mismatch)?
            .remaining_session_notional
            .is_none()
    );
    assert_eq!(
        build_limits_status(
            account,
            &policy,
            crate::internal::audit::LiveRateCounts::default()
        )?
        .remaining_session_notional
        .ok_or("full budget")?
        .amount,
        Decimal::from(100)
    );
    Ok(())
}
