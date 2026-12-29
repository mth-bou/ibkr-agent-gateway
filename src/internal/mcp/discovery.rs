//! MCP discovery metadata. Hints describe effects and never authorize execution.

use super::{ToolSchema, tools::orders_paper::PAPER_ORDER_SIMULATE_TOOL};
use serde_json::{Value, json};

enum Effect {
    LocalRead,
    BrokerRead,
    Keepalive,
    Preview,
    Approval,
    LocalOrder,
    BrokerOrder,
}

impl ToolSchema {
    pub(crate) fn discovery_entry(self) -> Value {
        let (effect, description) = metadata(&self.name);
        let read_only = matches!(effect, Effect::LocalRead | Effect::BrokerRead);
        // A bounded idempotency window is not a guarantee of safe retries.
        json!({
            "name": self.name,
            "description": description,
            "inputSchema": self.input_schema,
            "outputSchema": self.output_schema,
            "annotations": {
                "scope": self.scope,
                "readOnlyHint": read_only,
                "destructiveHint": matches!(effect, Effect::BrokerOrder | Effect::LocalOrder),
                "idempotentHint": read_only,
                "openWorldHint": matches!(effect, Effect::BrokerRead | Effect::Keepalive | Effect::Preview | Effect::BrokerOrder),
            }
        })
    }
}

fn metadata(name: &str) -> (Effect, &'static str) {
    use Effect::*;
    if let Some(report) = super::insights::find(name) {
        return (BrokerRead, report.description);
    }
    match name {
        "ibkr_health" => (
            LocalRead,
            "Check that the gateway process responds without contacting the broker.",
        ),
        "ibkr_backend_status" => (
            BrokerRead,
            "Check broker connectivity and the current session status.",
        ),
        "ibkr_session_requirements" => (
            BrokerRead,
            "Check the broker session for required manual login or other user action.",
        ),
        "ibkr_session_renew" => (
            Keepalive,
            "Send a keepalive for the current broker session. Manual login may still be required.",
        ),
        "ibkr_kill_switch_status" => (
            LocalRead,
            "Check whether the live trading kill switch blocks orders.",
        ),
        "ibkr_accounts_list" => (
            BrokerRead,
            "List visible accounts and their account_id values for account-specific tools.",
        ),
        "ibkr_account_metadata" => (
            BrokerRead,
            "Read known account capabilities and restrictions.",
        ),
        "ibkr_account_summary" => (
            BrokerRead,
            "Read balances and valuation totals for one account.",
        ),
        "ibkr_pnl_daily" => (BrokerRead, "Read daily profit and loss for one account."),
        "ibkr_pnl_realtime" => (
            BrokerRead,
            "Read the latest available account profit and loss snapshot.",
        ),
        "ibkr_positions_list" => (
            BrokerRead,
            "List current holdings and quantities for one account.",
        ),
        "ibkr_portfolio_snapshot" => (
            BrokerRead,
            "Read a consolidated portfolio snapshot for one account.",
        ),
        "ibkr_contracts_search" => (
            BrokerRead,
            "Search for matching contracts and compare candidate contract IDs.",
        ),
        "ibkr_contract_resolve" => (
            BrokerRead,
            "Resolve a symbol to a single contract. Use ibkr_contracts_search for ambiguous matches.",
        ),
        "ibkr_market_snapshot" => (
            BrokerRead,
            "Read a market data snapshot for a contract_id. Check freshness and delay before use.",
        ),
        "ibkr_historical_bars" => (
            BrokerRead,
            "Read historical bars for a contract over a duration and bar size during regular trading hours.",
        ),
        "ibkr_options_chain" => (
            BrokerRead,
            "List available option contracts for an underlying symbol.",
        ),
        "ibkr_option_greeks" => (
            BrokerRead,
            "Read the available greeks for one option contract_id.",
        ),
        "ibkr_market_depth" => (
            BrokerRead,
            "Read available bid and ask levels for a contract.",
        ),
        "ibkr_scanner_run" => (
            BrokerRead,
            "Run a market scan using a supported scanner code.",
        ),
        "ibkr_news_list" => (
            BrokerRead,
            "List news headlines for a symbol and article IDs for ibkr_news_article.",
        ),
        "ibkr_news_article" => (BrokerRead, "Retrieve a news article by its article_id."),
        "ibkr_fundamentals_get" => (BrokerRead, "Retrieve company fundamentals for a symbol."),
        "ibkr_market_session" => (
            BrokerRead,
            "Check trading session information for an exchange.",
        ),
        "ibkr_market_holidays" => (BrokerRead, "List market holidays for an exchange."),
        "ibkr_currency_rate" => (
            BrokerRead,
            "Read the exchange rate from a base currency to a quote currency.",
        ),
        "ibkr_transfer_history" => (BrokerRead, "List historical transfers for an account."),
        "ibkr_orders_list" => (
            BrokerRead,
            "List current broker orders and their IDs for one account.",
        ),
        "ibkr_orders_history" => (
            BrokerRead,
            "Read order history with optional time, status and result limits.",
        ),
        "ibkr_order_status" => (
            BrokerRead,
            "Check the current status of an order by account and broker_order_id.",
        ),
        "ibkr_executions_list" => (BrokerRead, "List broker executions for one account."),
        "ibkr_limits_status" => (
            LocalRead,
            "Inspect configured live trading limits and current account usage.",
        ),
        "ibkr_audit_tail" => (LocalRead, "Inspect recent verified gateway audit events."),
        "ibkr_audit_export" => (
            LocalRead,
            "Return a bounded export of redacted audit events in JSON Lines format.",
        ),
        "ibkr_order_preview" => (
            Preview,
            "Validate and save an expiring preview for one visible account without submitting an order. Check account_mode before requesting approval.",
        ),
        "ibkr_bracket_order_preview" => (
            Preview,
            "Save entry, take-profit and stop-loss previews for one visible account and account_mode without submitting orders.",
        ),
        "ibkr_approvals_create" => (
            Approval,
            "Record a time-limited approval for an existing paper preview. Requires explicit authorization.",
        ),
        PAPER_ORDER_SIMULATE_TOOL => (
            LocalRead,
            "Simulate an unexpired paper preview locally. Returns a receipt without broker submission or reusable approval.",
        ),
        "ibkr_paper_order_submit" => (
            BrokerOrder,
            "Submit an approved order through the configured paper writer. Check the returned status.",
        ),
        "ibkr_paper_order_cancel" => (
            BrokerOrder,
            "Request cancellation of a paper order by broker_order_id.",
        ),
        "ibkr_paper_order_modify" => (
            BrokerOrder,
            "Change the specified fields of an existing paper order.",
        ),
        "ibkr_paper_bracket_order_submit" => (
            LocalOrder,
            "Consume three approvals to simulate a paper bracket order with the local candidate writer.",
        ),
        "ibkr_live_order_submit" => (
            BrokerOrder,
            "Submit an approved live order. This can trade real funds. Confirm the preview and account first.",
        ),
        "ibkr_live_order_cancel" => (
            BrokerOrder,
            "Request cancellation of a live broker order. Check its status for any fills.",
        ),
        "ibkr_live_order_modify" => (
            BrokerOrder,
            "Modify a live broker order with an approved preview. This can change real financial exposure.",
        ),
        "ibkr_live_bracket_order_submit" => (
            BrokerOrder,
            "Submit three approved live order legs sequentially. Partial execution can leave real financial exposure.",
        ),
        _ => (BrokerOrder, "Unclassified gateway operation."),
    }
}

#[test]
fn newly_registered_tools_default_to_conservative_effect_hints() {
    let mut tool = super::tools::audit::audit_tail_schema();
    tool.name = "unclassified".into();
    let hints = &tool.discovery_entry()["annotations"];
    assert_eq!(hints["destructiveHint"], true);
    assert_eq!(hints["openWorldHint"], true);
    assert_eq!(hints["readOnlyHint"], false);
    assert_eq!(hints["idempotentHint"], false);
}
