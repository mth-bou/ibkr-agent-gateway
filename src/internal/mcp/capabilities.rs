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
