//! One bounded set of account reads per polling pass.
use crate::internal::{
    backend::IbkrBackend,
    domain::{AccountId, ErrorCode, GatewayError, ReadOnlyOrderRecord},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::{Instant, timeout_at};

type Index = BTreeMap<String, Option<ReadOnlyOrderRecord>>;
pub(super) struct OrderLookup<'a> {
    backend: &'a dyn IbkrBackend,
    deadline: Instant,
    accounts: BTreeMap<String, Result<Index, GatewayError>>,
    by_client_id: bool,
}
impl<'a> OrderLookup<'a> {
    pub fn new(backend: &'a dyn IbkrBackend, by_client_id: bool) -> Self {
        Self {
            backend,
            deadline: Instant::now() + Duration::from_secs(30),
            accounts: BTreeMap::new(),
            by_client_id,
        }
    }
    pub async fn find(
        &mut self,
        account: &AccountId,
        id: &str,
    ) -> Result<ReadOnlyOrderRecord, GatewayError> {
        if Instant::now() >= self.deadline {
            return Err(unresolved());
        }
        if !self.backend.prefers_order_snapshot() {
            return timeout_at(self.deadline, self.backend.order_status(account, id))
                .await
                .map_err(|_| unresolved())?;
        }
        if !self.accounts.contains_key(account.as_str()) {
            let result = timeout_at(self.deadline, self.backend.orders(account))
                .await
                .map_err(|_| unresolved())?
                .map(|orders| {
                    let mut index = Index::new();
                    for order in orders {
                        if order.account_id != *account {
                            continue;
                        }
                        let key = if self.by_client_id {
                            let Some(value) = order.client_order_id.clone() else {
                                continue;
                            };
                            value
                        } else {
                            order.broker_order_id.as_str().to_owned()
                        };
                        // A duplicate is ambiguous, including when both statuses agree.
                        index
                            .entry(key)
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some(order));
                    }
                    index
                });
            self.accounts.insert(account.as_str().to_owned(), result);
        }
        let index = self
            .accounts
            .get(account.as_str())
            .ok_or_else(unresolved)?
            .as_ref()
            .map_err(Clone::clone)?;
        index.get(id).and_then(Clone::clone).ok_or_else(unresolved)
    }
}
fn unresolved() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerCapabilityUnavailable,
        "Order lookup expired, absent or ambiguous",
        true,
        None,
    )
}
