//! Pure domain types for the IBKR agent gateway.
//!
//! This crate must stay free of HTTP, MCP, OAuth, storage, config loading, and
//! provider SDK concerns.

pub mod account;
pub mod account_activity;
pub mod calendar;
pub mod contract;
pub mod error;
pub mod fundamentals;
pub mod identifiers;
pub mod market;
pub mod market_depth;
pub mod money;
pub mod news;
pub mod options;
pub mod order;
pub mod order_group;
pub mod order_history;
pub mod order_preview;
pub mod pnl;
pub mod scanner;

pub use account::{
    AccountCapabilityProfile, AccountMarginProfile, AccountMode, BrokerAccount, BrokerBackendKind,
    BrokerSessionStatus, BrokerSessionVisibility,
};
pub use account_activity::{CurrencyRate, TransferHistory, TransferRecord};
pub use calendar::{MarketHoliday, MarketHolidays, MarketSession};
pub use contract::{AssetClass, ContractCandidate};
pub use error::{ErrorCode, GatewayError};
pub use fundamentals::FundamentalsReport;
pub use identifiers::{
    AccountId, AccountIdHash, AuditEventId, BrokerOrderId, ContractId, LocalUserId, RequestId,
    SessionId,
};
pub use market::{
    HistoricalBar, HistoricalBarsRequest, MarketDataPolicy, MarketDataStatus, MarketSnapshot,
    MissingTimestampPolicy, StalePolicy,
};
pub use market_depth::{MarketDepth, MarketDepthLevel};
pub use money::{CurrencyCode, Money, Quantity};
pub use news::{NewsArticle, NewsArticleMeta, NewsList};
pub use options::{OptionChain, OptionChainEntry, OptionGreeks, OptionRight};
pub use order::{ForbiddenWriteAction, OrderSide, ReadOnlyOrderRecord, ReadOnlyOrderStatus};
pub use order_group::{
    BracketOrderPreview, OrderGroupId, OrderGroupLifecycle, OrderGroupStatus, ValidatedOrderGroup,
};
pub use order_history::{HistoricalOrderRecord, OrdersHistory, OrdersHistoryRequest};
pub use order_preview::{
    OrderContractInput, OrderIntent, OrderIntentId, OrderPreview, OrderPreviewId, PreviewOrderType,
    TimeInForce, ValidatedOrder, ValidatedOrderId,
};
pub use pnl::{PnlRealtime, PnlRealtimeRow, PnlSnapshot};
pub use scanner::{ScannerResult, ScannerRun};

#[cfg(test)]
mod tests {
    use super::{AccountId, CurrencyCode, ErrorCode, GatewayError, MarketDataPolicy};

    #[test]
    fn default_order_identifiers_are_fresh_and_not_sentinel_values() {
        use super::{OrderGroupId, OrderIntentId, OrderPreviewId, ValidatedOrderId};
        let ids = [
            OrderGroupId::default().as_uuid(),
            OrderIntentId::default().as_uuid(),
            OrderPreviewId::default().as_uuid(),
            ValidatedOrderId::default().as_uuid(),
        ];
        assert!(ids.iter().all(|id| !id.is_nil()));
        assert_eq!(
            ids.into_iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            ids.len()
        );
    }

    #[test]
    fn rejects_empty_account_id() {
        assert!(AccountId::new("  ").is_none());
    }

    #[test]
    fn normalizes_currency_code() {
        assert_eq!(
            CurrencyCode::new("usd").as_ref().map(CurrencyCode::as_str),
            Some("USD")
        );
    }

    #[test]
    fn rejects_invalid_currency_code() {
        assert!(CurrencyCode::new("US").is_none());
    }

    #[test]
    fn market_data_policy_default_is_positive() {
        let policy = MarketDataPolicy::default();
        assert!(policy.max_snapshot_age_seconds > 0);
    }

    #[test]
    fn gateway_error_carries_stable_code() {
        let error = GatewayError::new(
            ErrorCode::ReadonlyWriteForbidden,
            "write refused",
            false,
            None,
        );
        assert_eq!(error.code, ErrorCode::ReadonlyWriteForbidden);
    }
}
