//! Shared in-memory gateway fixtures for both MCP transports.

mod orders;
mod protocol;
#[cfg(feature = "unstable-internal-test-support")]
mod runtime;

use super::*;
use crate::internal::audit::{AuditHmacKey, AuditTailRequest};
use crate::internal::auth::{
    ACCOUNTS_READ, APPROVALS_CREATE, HEALTH_READ, ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW, ScopeSet,
};
use crate::internal::backend::{FakeBackend, FakeFixtureStore};
use crate::internal::config::LiveTradingConfig;
use crate::internal::domain::{ErrorCode, GatewayError, OrderPreviewId};
use crate::internal::orders::LocalCandidateLiveWriter;
use std::sync::Arc;

#[cfg(feature = "unstable-internal-test-support")]
use crate::internal::{
    auth::LOCAL_SCOPES,
    config::PaperTradingConfig,
    domain::{AccountId, AssetClass, CurrencyCode, Money, Quantity},
    orders::LocalCandidatePaperWriter,
    risk::{LiveFrequencyLimit, LiveLimitPolicy, LiveSessionLimit},
};
#[cfg(feature = "unstable-internal-test-support")]
use rust_decimal::Decimal;

pub(super) async fn test_writer() -> Result<SqliteAuditWriter, GatewayError> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    SqliteAuditWriter::connect("sqlite::memory:", key).await
}

pub(super) fn fake_backend() -> FakeBackend {
    FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"))
}

async fn stdio_request(
    backend: &FakeBackend,
    writer: &SqliteAuditWriter,
    scopes: &ScopeSet,
    request: &Value,
) -> Option<Value> {
    let live_writer = LocalCandidateLiveWriter;
    let live_config = LiveTradingConfig::default();
    let runtime = StdioToolRuntime {
        backend,
        audit_writer: writer,
        scopes,
        user_id: LocalUserId::from_static("mcp-test"),
        request_id: None,
        session_id: SessionId::new(),
        live_config: &live_config,
        live_writer: &live_writer,
        live_limit_policy: None,
        paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
        paper_trading_config: &crate::internal::config::PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![crate::internal::domain::AccountId::from_static("DU1234567")],
        },
        simulate_paper_groups: true,
        enable_paper_simulation: false,
    };
    handle_stdio_request(&runtime, request).await
}

fn mcp_text_payload(response: &Value) -> Result<Value, GatewayError> {
    let Some(text) = response["result"]["content"][0]["text"].as_str() else {
        return Err(GatewayError::new(
            ErrorCode::OutputUnsafe,
            "MCP response did not include text content",
            false,
            None,
        ));
    };
    serde_json::from_str(text).map_err(|_| {
        GatewayError::new(
            ErrorCode::OutputUnsafe,
            "MCP response text was not valid JSON",
            false,
            None,
        )
    })
}

#[cfg(feature = "unstable-internal-test-support")]
pub(super) struct Harness {
    pub(super) backend: FakeBackend,
    pub(super) audit: SqliteAuditWriter,
    pub(super) scopes: ScopeSet,
    pub(super) live: LiveTradingConfig,
    pub(super) policy: LiveLimitPolicy,
    pub(super) paper: PaperTradingConfig,
    pub(super) remote: RemoteMcpConfig,
}

#[cfg(feature = "unstable-internal-test-support")]
impl Harness {
    pub(super) async fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let usd = CurrencyCode::new("USD").ok_or("currency")?;
        let money = |amount| Money {
            amount: Decimal::from(amount),
            currency: usd.clone(),
        };
        Ok(Self {
            backend: fake_backend(),
            audit: test_writer().await?,
            scopes: ScopeSet::local_with_live(LOCAL_SCOPES.iter().copied())?,
            live: LiveTradingConfig {
                enabled: false,
                allowed_accounts: vec![AccountId::from_static("U1234567")],
                risk_policy_id: Some("runtime-regression".to_string()),
                paper_to_live_checklist_acknowledged: true,
                ..LiveTradingConfig::default()
            },
            policy: LiveLimitPolicy {
                policy_id: "runtime-regression".to_string(),
                enabled: true,
                max_quantity: Some(Quantity::new(Decimal::from(100))),
                max_notional: Some(money(100_000)),
                allowed_symbols: vec!["AAPL".to_string()],
                allowed_asset_classes: vec![AssetClass::Stock],
                frequency_limit: Some(LiveFrequencyLimit {
                    max_orders: 10,
                    window_seconds: 60,
                }),
                session_limit: Some(LiveSessionLimit {
                    reset_daily_utc: false,
                    max_orders_per_session: 100,
                    max_session_notional: Some(money(1_000_000)),
                }),
                max_price_deviation_bps: Some(500),
                max_quote_age_seconds: Some(30),
            },
            paper: PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![AccountId::from_static("DU1234567")],
            },
            remote: RemoteMcpConfig {
                enabled: true,
                bind_address: "127.0.0.1:0".to_string(),
                resource: Some(url::Url::parse("https://gateway.example/mcp")?),
                issuer: Some(url::Url::parse("https://issuer.example/")?),
                jwks_url: Some(url::Url::parse("https://issuer.example/jwks")?),
                audiences: vec!["https://gateway.example/mcp".to_string()],
                allowed_scopes: LOCAL_SCOPES
                    .iter()
                    .map(|scope| (*scope).to_string())
                    .collect(),
                token_id_hmac_secret: Some(
                    "synthetic-runtime-audit-secret-synthetic-only-0123456789".to_string(),
                ),
                ..RemoteMcpConfig::default()
            },
        })
    }

    pub(super) fn tools(&self) -> StdioToolRuntime<'_> {
        StdioToolRuntime {
            backend: &self.backend,
            audit_writer: &self.audit,
            scopes: &self.scopes,
            user_id: LocalUserId::from_static("runtime-regression"),
            request_id: None,
            session_id: SessionId::new(),
            live_config: &self.live,
            live_writer: &LocalCandidateLiveWriter,
            live_limit_policy: Some(&self.policy),
            paper_writer: &LocalCandidatePaperWriter,
            paper_trading_config: &self.paper,
            simulate_paper_groups: true,
            enable_paper_simulation: false,
        }
    }

    pub(super) async fn call(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        handle_stdio_request(
            &self.tools(),
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":arguments}}),
        )
        .await
        .ok_or_else(|| "missing MCP response".into())
    }
}

#[cfg(feature = "unstable-internal-test-support")]
pub(super) fn single_preview_args(account: &str) -> Value {
    json!({"account_id":account,"symbol":"AAPL","side":"buy","quantity":"1","order_type":"limit","time_in_force":"day","limit_price":"100"})
}
