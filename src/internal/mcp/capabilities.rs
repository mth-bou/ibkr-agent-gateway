//! Static deployment capabilities. Session and account entitlements are checked on use.
use crate::internal::{
    config::{LiveTradingConfig, PaperTradingConfig},
    domain::BrokerBackendKind,
    risk::LiveLimitPolicy,
};

#[derive(Clone, Copy)]
pub(crate) struct Capabilities {
    backend: BrokerBackendKind,
    limits: bool,
    live: bool,
    paper: bool,
    pub paper_groups: bool,
    pub simulation: bool,
}

impl Capabilities {
    // A standalone schema catalog is independent of any deployed server.
    pub(crate) const CATALOG: Self = Self {
        backend: BrokerBackendKind::Fake,
        limits: true,
        live: true,
        paper: true,
        paper_groups: true,
        simulation: false,
    };

    pub(crate) fn new(
        backend: BrokerBackendKind,
        live: &LiveTradingConfig,
        policy: Option<&LiveLimitPolicy>,
        paper: &PaperTradingConfig,
        paper_groups: bool,
        simulation: bool,
    ) -> Self {
        let limits = policy.is_some_and(|p| {
            p.enabled && Some(p.policy_id.as_str()) == live.risk_policy_id.as_deref()
        });
        Self {
            backend,
            limits,
            live: live.enabled && limits,
            paper: paper.enabled,
            paper_groups,
            simulation: simulation && backend == BrokerBackendKind::Fake && paper.enabled,
        }
    }

    pub(crate) fn supports(self, name: &str) -> bool {
        use BrokerBackendKind::*;
        match name {
            "ibkr_limits_status" => self.limits,
            "ibkr_live_bracket_order_submit" => self.live && self.backend == Fake,
            "ibkr_live_order_submit" | "ibkr_live_order_modify" | "ibkr_live_order_cancel" => {
                self.live
            }
            "ibkr_approvals_create"
            | "ibkr_paper_order_submit"
            | "ibkr_paper_order_modify"
            | "ibkr_paper_order_cancel" => self.paper,
            "ibkr_paper_bracket_order_submit" => self.paper && self.paper_groups,
            "ibkr_pnl_daily"
            | "ibkr_pnl_realtime"
            | "ibkr_orders_history"
            | "ibkr_options_chain"
            | "ibkr_market_depth"
            | "ibkr_scanner_run"
            | "ibkr_news_list"
            | "ibkr_news_article"
            | "ibkr_fundamentals_get"
            | "ibkr_market_session"
            | "ibkr_market_holidays"
            | "ibkr_transfer_history" => self.backend == Fake,
            _ => super::insights::find(name).is_none_or(|t| t.supported(self.backend)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::auth::{LOCAL_SCOPES, ScopeSet};
    use crate::internal::domain::GatewayError;
    use crate::internal::mcp::registry::transport_tool_schemas;
    use std::collections::BTreeMap;

    #[test]
    fn documented_tool_matrix_matches_discovery() -> Result<(), GatewayError> {
        use BrokerBackendKind::{ClientPortalGateway, Fake, SidecarRelay};

        let scopes = ScopeSet::local_with_live(LOCAL_SCOPES.iter().copied())?;
        let mut matrix = BTreeMap::new();
        for (backend, label) in [
            (Fake, "Demo"),
            (ClientPortalGateway, "Portal"),
            (SidecarRelay, "Relay"),
        ] {
            // Compare maximum discovery with optional policies and local candidates enabled.
            let capabilities = Capabilities {
                backend,
                simulation: backend == Fake,
                ..Capabilities::CATALOG
            };
            for tool in transport_tool_schemas(&scopes, capabilities) {
                matrix
                    .entry((tool.name, tool.scope))
                    .or_insert_with(Vec::new)
                    .push(label);
            }
        }
        let rows: Vec<_> = include_str!("../../../docs/mcp-local.md")
            .lines()
            .filter(|line| line.starts_with("| `ibkr_"))
            .collect();
        assert_eq!(rows.len(), matrix.len(), "MCP registry row count");
        for ((name, scope), backends) in matrix {
            let availability = if backends.len() == 3 {
                "All".to_owned()
            } else {
                backends.join(", ")
            };
            let row = format!("| `{name}` | `{scope}` | {availability} |");
            assert!(rows.contains(&row.as_str()), "Missing or stale row: {row}");
        }
        Ok(())
    }

    #[test]
    fn broker_catalog_skips_unimplemented_endpoints_and_absent_policies() {
        for backend in [
            BrokerBackendKind::ClientPortalGateway,
            BrokerBackendKind::SidecarRelay,
        ] {
            let c = Capabilities::new(
                backend,
                &LiveTradingConfig::default(),
                None,
                &PaperTradingConfig::default(),
                false,
                true,
            );
            for name in [
                "ibkr_pnl_daily",
                "ibkr_pnl_realtime",
                "ibkr_orders_history",
                "ibkr_limits_status",
                "ibkr_news_list",
                "ibkr_live_order_submit",
                "ibkr_paper_order_submit",
                "ibkr_live_bracket_order_submit",
            ] {
                assert!(!c.supports(name), "{name}");
            }
            assert!(!c.simulation);
            assert!(c.supports("ibkr_positions_list"));
            assert!(c.supports("ibkr_portfolio_exposure"));
            for name in [
                "ibkr_cash_balances",
                "ibkr_transactions_history",
                "ibkr_portfolio_risk",
                "ibkr_instrument_details",
                "ibkr_portfolio_greeks",
                "ibkr_event_calendar",
                "ibkr_order_impact",
                "ibkr_order_reconciliation",
            ] {
                assert_eq!(
                    c.supports(name),
                    backend == BrokerBackendKind::ClientPortalGateway,
                    "{name}"
                );
            }
        }
    }
}
