//! Client Portal paper write adapter boundary.
//!
//! Paper trading uses the same Client Portal Gateway order endpoints as live
//! trading, but targets paper accounts. This adapter wires those broker calls
//! behind [`crate::internal::orders::PaperOrderWriter`] so paper validation can
//! run end-to-end before any live workflow is enabled.

use super::client::ClientPortalClient;
use super::live_writer::{
    build_submit_body, interpret_cancel_response, interpret_submit_response,
    validate_single_order_target,
};
use super::ticket_modify::{block_ticket, modify_ticket, remember_submit};
use crate::internal::audit::SqliteAuditWriter;
use crate::internal::config::PaperTradingConfig;
use crate::internal::domain::{AccountId, BrokerOrderId, ErrorCode, GatewayError, ValidatedOrder};
use crate::internal::orders::{
    IdempotencyKey, OrderModifyFields, PaperCancelReceipt, PaperModifyReceipt, PaperOrderWriter,
    PaperSubmitReceipt,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Paper submit response mapped from a broker adapter.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClientPortalPaperSubmitResponse {
    /// Paper broker order id.
    pub broker_order_id: BrokerOrderId,
}

/// Paper cancel response mapped from a broker adapter.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClientPortalPaperCancelResponse {
    /// Paper broker order id.
    pub broker_order_id: BrokerOrderId,
    /// Whether cancellation was accepted.
    pub accepted: bool,
}

/// Paper order writer backed by a Client Portal Gateway.
#[derive(Clone)]
pub struct ClientPortalPaperWriter {
    client: ClientPortalClient,
    ticket_store: Option<SqliteAuditWriter>,
    paper_config: PaperTradingConfig,
}

impl ClientPortalPaperWriter {
    /// Enables complete-ticket persistence for safe modification across restarts.
    #[must_use]
    pub fn with_ticket_store(mut self, store: SqliteAuditWriter) -> Self {
        self.ticket_store = Some(store);
        self
    }

    /// Creates a fail-closed writer with paper trading disabled.
    /// Use [`Self::with_config`] to authorize deployment-owned paper accounts.
    #[must_use]
    pub fn new(client: ClientPortalClient) -> Self {
        Self {
            client,
            ticket_store: None,
            paper_config: PaperTradingConfig::default(),
        }
    }

    /// Creates a broker writer with explicit deployment-owned paper authorization.
    #[must_use]
    pub fn with_config(client: ClientPortalClient, paper_config: PaperTradingConfig) -> Self {
        Self {
            client,
            ticket_store: None,
            paper_config,
        }
    }

    /// Applies the explicit deployment policy to an existing writer.
    #[must_use]
    pub fn with_paper_config(mut self, paper_config: PaperTradingConfig) -> Self {
        self.paper_config = paper_config;
        self
    }

    fn validate_account(&self, account_id: &AccountId) -> Result<(), GatewayError> {
        if !is_paper_account(account_id)
            || !self.paper_config.enabled
            || !self.paper_config.allowed_accounts.contains(account_id)
        {
            return Err(GatewayError::new(
                ErrorCode::PaperTradingDisabled,
                "Paper writer requires an explicitly enabled, allowlisted DU paper account",
                false,
                Some("Configure paper_trading.enabled and a DU account allowlist".to_string()),
            ));
        }
        Ok(())
    }
}

pub(crate) fn is_paper_account(account_id: &AccountId) -> bool {
    account_id
        .as_str()
        .strip_prefix("DU")
        .is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[async_trait]
impl PaperOrderWriter for ClientPortalPaperWriter {
    async fn submit_paper(
        &self,
        order: &ValidatedOrder,
        idempotency_key: &IdempotencyKey,
    ) -> Result<PaperSubmitReceipt, GatewayError> {
        if let Some(store) = &self.ticket_store {
            store.ensure_workflow_writes_allowed().await?;
        }
        self.validate_account(&order.account_id)?;
        let body = build_submit_body(order, idempotency_key)?;
        let path = ["iserver", "account", order.account_id.as_str(), "orders"];
        let response: Value = self.client.post_order(&path, &body).await?;
        let (broker_order_id, broker_status) = interpret_submit_response(&response)?;
        remember_submit(
            &self.client,
            self.ticket_store.as_ref(),
            order,
            idempotency_key,
            &broker_order_id,
            broker_status.as_deref(),
        )
        .await?;
        Ok(PaperSubmitReceipt {
            broker_order_id,
            broker_status,
        })
    }

    async fn cancel_paper(
        &self,
        account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<PaperCancelReceipt, GatewayError> {
        if let Some(store) = &self.ticket_store {
            store.ensure_workflow_writes_allowed().await?;
        }
        self.validate_account(account_id)?;
        validate_single_order_target(broker_order_id)?;
        let path = [
            "iserver",
            "account",
            account_id.as_str(),
            "order",
            broker_order_id.as_str(),
        ];
        block_ticket(
            &self.client,
            self.ticket_store.as_ref(),
            account_id,
            broker_order_id,
        )
        .await?;
        let response: Value = self.client.delete_json(&path).await?;
        let (accepted, broker_status) =
            interpret_cancel_response(&response, account_id, broker_order_id)?;
        Ok(PaperCancelReceipt {
            broker_order_id: broker_order_id.clone(),
            accepted,
            broker_status,
        })
    }

    async fn modify_paper(
        &self,
        account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
        changes: &OrderModifyFields,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<PaperModifyReceipt, GatewayError> {
        if let Some(store) = &self.ticket_store {
            store.ensure_workflow_writes_allowed().await?;
        }
        self.validate_account(account_id)?;
        let (accepted, broker_status) = modify_ticket(
            &self.client,
            self.ticket_store.as_ref(),
            account_id,
            broker_order_id,
            changes,
            None,
        )
        .await?;
        Ok(PaperModifyReceipt {
            broker_order_id: broker_order_id.clone(),
            accepted,
            broker_status,
        })
    }
}
