//! One bounded set of account reads per polling pass.
use crate::internal::{
    backend::IbkrBackend,
    domain::{AccountId, ErrorCode, GatewayError, ReadOnlyOrderRecord},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::{Instant, timeout_at};

// Maintenance needs only read-only order lookups. Keep the writer and the
// rest of the broker session out of the polling loop.
pub(super) trait OrderSource: Sync {
    fn prefers_order_snapshot(&self) -> bool;
    async fn orders(&self, account: &AccountId) -> Result<Vec<ReadOnlyOrderRecord>, GatewayError>;
    async fn order_status(
        &self,
        account: &AccountId,
        id: &str,
    ) -> Result<ReadOnlyOrderRecord, GatewayError>;
}

impl OrderSource for dyn IbkrBackend + '_ {
    fn prefers_order_snapshot(&self) -> bool {
        IbkrBackend::prefers_order_snapshot(self)
    }
    async fn orders(&self, account: &AccountId) -> Result<Vec<ReadOnlyOrderRecord>, GatewayError> {
        IbkrBackend::orders(self, account).await
    }
    async fn order_status(
        &self,
        account: &AccountId,
        id: &str,
    ) -> Result<ReadOnlyOrderRecord, GatewayError> {
        IbkrBackend::order_status(self, account, id).await
    }
}

type Index = BTreeMap<String, Option<ReadOnlyOrderRecord>>;
pub(super) struct OrderLookup<'a, B: OrderSource + ?Sized> {
    backend: &'a B,
    deadline: Instant,
    accounts: BTreeMap<String, Result<Index, GatewayError>>,
    by_client_id: bool,
}
impl<'a, B: OrderSource + ?Sized> OrderLookup<'a, B> {
    pub fn new(backend: &'a B, by_client_id: bool) -> Self {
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

#[cfg(test)]
pub(super) mod fixtures {
    use super::*;
    use crate::internal::domain::{BrokerOrderId, ReadOnlyOrderStatus};
    use std::sync::atomic::{AtomicU32, Ordering};

    #[derive(Default)]
    pub(crate) struct OrderFixture {
        direct: Option<(String, ReadOnlyOrderRecord)>,
        snapshot: Option<Vec<ReadOnlyOrderRecord>>,
        pub(crate) reads: AtomicU32,
        pub(crate) before_snapshot: Option<tokio::sync::Barrier>,
    }

    impl OrderFixture {
        pub(crate) fn found(id: &str, order: ReadOnlyOrderRecord) -> Self {
            Self {
                direct: Some((id.into(), order)),
                ..Self::default()
            }
        }

        pub(crate) fn snapshot(orders: Vec<ReadOnlyOrderRecord>) -> Self {
            Self {
                snapshot: Some(orders),
                ..Self::default()
            }
        }
    }

    impl OrderSource for OrderFixture {
        fn prefers_order_snapshot(&self) -> bool {
            self.snapshot.is_some()
        }

        async fn orders(
            &self,
            _account: &AccountId,
        ) -> Result<Vec<ReadOnlyOrderRecord>, GatewayError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            if let Some(barrier) = &self.before_snapshot {
                barrier.wait().await;
            }
            self.snapshot.clone().ok_or_else(unresolved)
        }

        async fn order_status(
            &self,
            _account: &AccountId,
            id: &str,
        ) -> Result<ReadOnlyOrderRecord, GatewayError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.direct
                .as_ref()
                .filter(|(expected, _)| expected == id)
                .map(|(_, order)| order.clone())
                .ok_or_else(unresolved)
        }
    }

    pub(crate) fn broker_order(
        account: &'static str,
        coid: &str,
        status: ReadOnlyOrderStatus,
    ) -> ReadOnlyOrderRecord {
        ReadOnlyOrderRecord {
            account_id: AccountId::from_static(account),
            broker_order_id: BrokerOrderId::from_static("broker-recovered"),
            client_order_id: Some(coid.into()),
            status,
            side: None,
            quantity: None,
            filled_quantity: None,
            contract_id: None,
            limit_price: None,
            currency: None,
            created_at: None,
            updated_at: None,
        }
    }

    #[tokio::test]
    async fn snapshots_isolate_accounts_and_reject_ambiguous_client_ids() -> Result<(), GatewayError>
    {
        let first = broker_order("DU1", "id", ReadOnlyOrderStatus::Filled);
        let other = broker_order("DU2", "id", ReadOnlyOrderStatus::Open);
        let mut anonymous = first.clone();
        anonymous.client_order_id = None;
        let fixture =
            OrderFixture::snapshot(vec![first.clone(), other.clone(), first.clone(), anonymous]);
        let mut lookup = OrderLookup::new(&fixture, true);
        assert!(lookup.find(&first.account_id, "id").await.is_err());
        assert!(
            lookup
                .find(&first.account_id, first.broker_order_id.as_str())
                .await
                .is_err()
        );
        assert_eq!(lookup.find(&other.account_id, "id").await?, other);
        assert_eq!(fixture.reads.load(Ordering::Relaxed), 2);

        lookup.deadline = Instant::now();
        assert!(lookup.find(&other.account_id, "id").await.is_err());
        assert!(
            lookup
                .find(&AccountId::from_static("DU3"), "id")
                .await
                .is_err()
        );
        assert_eq!(fixture.reads.load(Ordering::Relaxed), 2);
        Ok(())
    }
}
