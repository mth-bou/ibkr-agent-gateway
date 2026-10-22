//! Contract search and resolution commands.

use crate::cli::{audit::build_cli_audit_event, output::print_output};
use crate::internal::audit::{AuditEventType, AuditResultStatus};
use crate::internal::auth::MARKETDATA_READ;
use crate::internal::backend::{IbkrBackend, resolve_unique_contract};
use crate::internal::domain::{
    AssetClass, ContractCandidate, CurrencyCode, ErrorCode, GatewayError,
};

/// Explicit operator filters applied to broker search candidates.
#[derive(Clone, Copy, Default)]
pub struct ContractFilters<'a> {
    pub asset_class: Option<AssetClass>,
    pub currency: Option<&'a CurrencyCode>,
    pub exchange: Option<&'a str>,
}

impl ContractFilters<'_> {
    fn is_empty(self) -> bool {
        self.asset_class.is_none() && self.currency.is_none() && self.exchange.is_none()
    }

    fn apply(self, candidates: Vec<ContractCandidate>) -> Vec<ContractCandidate> {
        if self.is_empty() {
            return candidates;
        }
        let mut filtered = candidates
            .into_iter()
            .filter(|candidate| {
                self.asset_class
                    .is_none_or(|asset| candidate.asset_class == asset)
                    && self.currency.is_none_or(|currency| {
                        candidate
                            .currency
                            .as_str()
                            .eq_ignore_ascii_case(currency.as_str())
                    })
                    && self.exchange.is_none_or(|exchange| {
                        candidate
                            .exchange
                            .as_deref()
                            .is_some_and(|value| value.eq_ignore_ascii_case(exchange))
                    })
            })
            .collect::<Vec<_>>();
        // Explicit filters establish uniqueness in the remaining candidate set,
        // even when the original broad query was marked ambiguous by the broker.
        let unique = filtered.len() == 1;
        for candidate in &mut filtered {
            candidate.is_unique_match = unique;
        }
        filtered
    }
}

/// Parses the asset classes supported by the domain before contacting the broker.
pub fn parse_asset_class(value: &str) -> Result<AssetClass, String> {
    if value.eq_ignore_ascii_case("stock") {
        Ok(AssetClass::Stock)
    } else if value.eq_ignore_ascii_case("etf") {
        Ok(AssetClass::Etf)
    } else {
        Err("asset class must be stock or etf".to_string())
    }
}

/// Validates and normalizes a CLI currency filter.
pub fn parse_currency(value: &str) -> Result<CurrencyCode, String> {
    CurrencyCode::new(value).ok_or_else(|| "currency must be a three-letter code".to_string())
}

/// Validates and normalizes an explicit CLI exchange filter.
pub fn parse_exchange(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        Err("exchange must not be empty".to_string())
    } else {
        Ok(value.to_ascii_uppercase())
    }
}

/// Runs `ibkr-agent contracts search`.
pub async fn search(
    backend: &dyn IbkrBackend,
    query: &str,
    filters: ContractFilters<'_>,
    json: bool,
) -> Result<(), GatewayError> {
    let value = filters.apply(backend.search_contracts(query).await?);
    let _event = build_cli_audit_event(
        "ibkr_contracts_search",
        MARKETDATA_READ,
        AuditEventType::ToolCompleted,
        AuditResultStatus::Completed,
    );
    print_output(json, "contract candidates returned", &value)
}

/// Runs `ibkr-agent contracts resolve`.
pub async fn resolve(
    backend: &dyn IbkrBackend,
    query: &str,
    filters: ContractFilters<'_>,
    json: bool,
) -> Result<(), GatewayError> {
    let value = if filters.is_empty() {
        backend.resolve_contract(query).await?
    } else {
        let candidates = filters.apply(backend.search_contracts(query).await?);
        if candidates.is_empty() {
            return Err(GatewayError::new(
                ErrorCode::InputInvalidContract,
                "No contract matches the requested filters",
                false,
                Some("Adjust the query, asset class, currency, or exchange".to_string()),
            ));
        }
        resolve_unique_contract(candidates)?
    };
    let _event = build_cli_audit_event(
        "ibkr_contract_resolve",
        MARKETDATA_READ,
        AuditEventType::ToolCompleted,
        AuditResultStatus::Completed,
    );
    print_output(json, "contract resolved", &value)
}
