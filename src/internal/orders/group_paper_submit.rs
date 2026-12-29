//! Paper bracket submit flow.

use super::{
    IdempotencyKey, IdempotencyStore, PaperOrderGroupWriter, idempotency::stable_request_hash,
};
use crate::internal::config::PaperTradingConfig;
use crate::internal::domain::{
    GatewayError, OrderGroupLifecycle, OrderGroupStatus, ValidatedOrderGroup,
};

/// Paper group submit request.
#[derive(Clone, Debug)]
pub struct PaperGroupSubmitRequest {
    /// Validated group.
    pub group: ValidatedOrderGroup,
    /// Idempotency key.
    pub idempotency_key: IdempotencyKey,
    /// Paper config.
    pub paper_config: PaperTradingConfig,
}

/// Submits a paper group through the configured writer.
pub async fn submit_paper_group_order(
    request: PaperGroupSubmitRequest,
    writer: &dyn PaperOrderGroupWriter,
    idempotency_store: &mut IdempotencyStore,
) -> Result<OrderGroupLifecycle, GatewayError> {
    super::approval_gate::validate_paper_account(&request.paper_config, &request.group.account_id)?;
    let request_hash = stable_request_hash("paper.group.submit", &request.group)?;
    if let Some(result) =
        idempotency_store.begin_or_replay(request.idempotency_key.clone(), request_hash)?
    {
        return Ok(result);
    }
    let receipt = writer
        .submit_paper_group(&request.group, &request.idempotency_key)
        .await?;
    let result = OrderGroupLifecycle {
        group_id: request.group.group_id,
        account_id: request.group.account_id,
        broker_order_ids: receipt.broker_order_ids,
        status: OrderGroupStatus::Submitted,
    };
    idempotency_store.complete(&request.idempotency_key, &result)?;
    Ok(result)
}
