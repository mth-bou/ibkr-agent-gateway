//! Paper order idempotency models.

use crate::internal::approval::{ApprovalId, ApprovalRecord};
use crate::internal::domain::{ErrorCode, GatewayError};
use crate::internal::encoding::bytes_to_lower_hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use time::{Duration, OffsetDateTime};

const DEFAULT_MAX_RECORDS: usize = 10_000;
const DEFAULT_TTL: Duration = Duration::hours(24);

/// Non-empty idempotency key for order writes.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct IdempotencyKey(String);

impl TryFrom<String> for IdempotencyKey {
    type Error = GatewayError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl IdempotencyKey {
    /// Creates a non-empty idempotency key.
    pub fn new(value: impl Into<String>) -> Result<Self, GatewayError> {
        let value = value.into();
        if value.trim().is_empty() {
            Err(GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Idempotency key is required",
                false,
                Some("Provide a stable idempotency key".to_string()),
            ))
        } else {
            Ok(Self(value))
        }
    }

    /// Returns the raw key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Stored idempotency record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    /// Idempotency key.
    pub key: IdempotencyKey,
    /// Canonical request hash.
    pub request_hash: String,
    /// Stored result hash when completed.
    pub result_hash: Option<String>,
    /// Creation timestamp.
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Result of an idempotency lookup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdempotencyDecision {
    /// First time this key is seen.
    New,
    /// Same key and same request hash were already recorded.
    Replayed,
}

#[derive(Clone, Debug)]
enum EntryState {
    Marker,
    Pending,
    Completed {
        payload: serde_json::Value,
        completed_at: OffsetDateTime,
    },
}

#[derive(Clone, Debug)]
struct Entry {
    record: IdempotencyRecord,
    state: EntryState,
    approval: Option<(ApprovalId, OffsetDateTime)>,
}

/// In-memory idempotency store for local order workflows and adapters.
#[derive(Clone, Debug)]
pub struct IdempotencyStore {
    records: BTreeMap<String, Entry>,
    max_records: usize,
    ttl: Duration,
}

impl IdempotencyStore {
    /// Creates a bounded in-memory idempotency store.
    ///
    /// Only standalone markers can be evicted early. New writes are refused
    /// if every slot holds a pending attempt or an unexpired receipt.
    /// The receipt TTL starts when the writer result is stored. Receipts
    /// consuming a one-use approval remain protected at least until it expires.
    /// Unresolved writer attempts remain protected for the store's lifetime.
    #[must_use]
    pub const fn bounded(max_records: usize, ttl: Duration) -> Self {
        Self {
            records: BTreeMap::new(),
            max_records,
            ttl,
        }
    }

    /// Returns the number of currently retained idempotency records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns true when no idempotency records are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Records or replays an idempotency key.
    pub fn record_or_replay(
        &mut self,
        key: IdempotencyKey,
        request_hash: impl Into<String>,
    ) -> Result<IdempotencyDecision, GatewayError> {
        self.reserve(key, request_hash.into(), EntryState::Marker, None)
    }

    fn reserve(
        &mut self,
        key: IdempotencyKey,
        request_hash: String,
        state: EntryState,
        approval: Option<&ApprovalRecord>,
    ) -> Result<IdempotencyDecision, GatewayError> {
        let now = OffsetDateTime::now_utc();
        self.purge_expired(now);

        if let Some(existing) = self.records.get(key.as_str()) {
            if existing.record.request_hash == request_hash {
                return Ok(IdempotencyDecision::Replayed);
            }
            return Err(GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Idempotency key conflicts with a previous request",
                false,
                Some("Use a new idempotency key for a different request".to_string()),
            ));
        }

        if let Some(approval) = approval
            && self.records.values().any(|entry| {
                entry
                    .approval
                    .as_ref()
                    .is_some_and(|(id, _)| id == &approval.approval_id)
            })
        {
            return Err(GatewayError::new(
                ErrorCode::ApprovalConsumed,
                "This approval is already reserved by another writer attempt",
                false,
                Some("Reconcile or replay the original request".into()),
            ));
        }
        if self.max_records == 0 {
            return Err(GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Idempotency store capacity is zero",
                true,
                Some("Configure a positive idempotency store capacity".to_string()),
            ));
        }
        if self.records.len() >= self.max_records {
            self.evict_oldest_marker()?;
        }

        self.records.insert(
            key.as_str().to_string(),
            Entry {
                record: IdempotencyRecord {
                    key,
                    request_hash,
                    result_hash: None,
                    created_at: now,
                },
                state,
                approval: approval.map(|record| (record.approval_id.clone(), record.expires_at)),
            },
        );
        Ok(IdempotencyDecision::New)
    }

    /// Reserves a new request or returns the original completed result.
    /// An unresolved writer attempt is never executed again automatically.
    pub(crate) fn begin_or_replay<T: serde::de::DeserializeOwned>(
        &mut self,
        key: IdempotencyKey,
        request_hash: String,
    ) -> Result<Option<T>, GatewayError> {
        self.begin_with_approval(key, request_hash, None)
    }

    pub(crate) fn begin_with_approval<T: serde::de::DeserializeOwned>(
        &mut self,
        key: IdempotencyKey,
        request_hash: String,
        approval: Option<&ApprovalRecord>,
    ) -> Result<Option<T>, GatewayError> {
        match self.reserve(key.clone(), request_hash, EntryState::Pending, approval)? {
            IdempotencyDecision::New => Ok(None),
            IdempotencyDecision::Replayed => {
                let Some(Entry {
                    state: EntryState::Completed { payload, .. },
                    ..
                }) = self.records.get(key.as_str())
                else {
                    return Err(GatewayError::new(
                        ErrorCode::PaperIdempotencyConflict,
                        "Previous writer attempt is unresolved; refusing another broker call",
                        false,
                        Some(
                            "Reconcile broker state before retrying an unresolved operation"
                                .to_string(),
                        ),
                    ));
                };
                serde_json::from_value(payload.clone())
                    .map(Some)
                    .map_err(|_| {
                        GatewayError::new(
                            ErrorCode::PaperIdempotencyConflict,
                            "Stored idempotency result has an incompatible type",
                            false,
                            None,
                        )
                    })
            }
        }
    }

    /// Only explicit pre-dispatch refusals can release a reservation. Unknown
    /// failures, interrupted futures and ambiguous replies keep ownership.
    pub(super) fn writer_result<T>(
        store: Option<&mut Self>,
        key: &IdempotencyKey,
        result: Result<T, GatewayError>,
    ) -> Result<T, GatewayError> {
        if let (Some(store), Err(error)) = (store, &result)
            && matches!(
                error.code,
                ErrorCode::BrokerRequestNotSent
                    | ErrorCode::LiveTradingDisabled
                    | ErrorCode::PaperTradingDisabled
                    | ErrorCode::OrderValidationFailed
            )
            && matches!(
                store.records.get(key.as_str()).map(|entry| &entry.state),
                Some(EntryState::Pending)
            )
        {
            store.records.remove(key.as_str());
        }
        result
    }

    /// Saves a successful receipt for subsequent calls with the same key.
    pub(crate) fn complete<T: Serialize>(
        &mut self,
        key: &IdempotencyKey,
        result: &T,
    ) -> Result<(), GatewayError> {
        let payload = serde_json::to_value(result).map_err(|_| {
            GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Unable to store idempotency receipt",
                false,
                None,
            )
        })?;
        let Some(entry) = self.records.get_mut(key.as_str()) else {
            return Err(GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Missing idempotency reservation for writer receipt",
                false,
                None,
            ));
        };
        entry.record.result_hash = Some(stable_request_hash("receipt", result)?);
        entry.state = EntryState::Completed {
            payload,
            completed_at: OffsetDateTime::now_utc(),
        };
        Ok(())
    }

    fn purge_expired(&mut self, now: OffsetDateTime) {
        let ttl = self.ttl;
        self.records.retain(|_, entry| match &entry.state {
            EntryState::Marker => now - entry.record.created_at <= ttl,
            EntryState::Pending => true,
            EntryState::Completed { completed_at, .. } => {
                now - *completed_at <= ttl
                    || entry
                        .approval
                        .as_ref()
                        .is_some_and(|(_, expiry)| now < *expiry)
            }
        });
    }

    fn evict_oldest_marker(&mut self) -> Result<(), GatewayError> {
        let Some(oldest_key) = self
            .records
            .iter()
            .filter(|(_, entry)| matches!(entry.state, EntryState::Marker))
            .min_by_key(|(_, entry)| entry.record.created_at)
            .map(|(key, _)| key.clone())
        else {
            return Err(GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Idempotency store is full of protected writer attempts",
                false,
                Some("Reconcile pending operations or wait for receipt expiry".to_string()),
            ));
        };
        self.records.remove(&oldest_key);
        Ok(())
    }
}

impl Default for IdempotencyStore {
    fn default() -> Self {
        Self::bounded(DEFAULT_MAX_RECORDS, DEFAULT_TTL)
    }
}

/// Builds a stable SHA-256 request hash from canonical JSON and a flow namespace.
pub fn stable_request_hash<T: Serialize>(
    namespace: &str,
    request: &T,
) -> Result<String, GatewayError> {
    let request_json = serde_json::to_vec(request).map_err(|_| {
        GatewayError::new(
            ErrorCode::PaperIdempotencyConflict,
            "Unable to build idempotency request hash",
            false,
            Some("Submit a serializable order request".to_string()),
        )
    })?;
    let mut hasher = Sha256::new();
    hasher.update(namespace.as_bytes());
    hasher.update(b":");
    hasher.update(&request_json);
    Ok(bytes_to_lower_hex(&hasher.finalize()))
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    #[test]
    fn deserialized_keys_obey_constructor_validation() -> Result<(), Box<dyn std::error::Error>> {
        for invalid in ["", " \t"] {
            assert!(serde_json::from_value::<IdempotencyKey>(invalid.into()).is_err());
        }
        let key = IdempotencyKey::new("order-123")?;
        let encoded = serde_json::to_string(&key)?;
        assert_eq!(encoded, r#""order-123""#);
        assert_eq!(serde_json::from_str::<IdempotencyKey>(&encoded)?, key);
        Ok(())
    }

    #[test]
    fn pending_writer_survives_expiry_and_capacity_pressure() -> Result<(), GatewayError> {
        let mut store = IdempotencyStore::bounded(1, Duration::hours(1));
        let key = IdempotencyKey::new("pending")?;
        store.begin_or_replay::<String>(key.clone(), "request".to_string())?;
        store.purge_expired(OffsetDateTime::now_utc() + Duration::hours(2));
        assert_eq!(store.len(), 1);
        assert!(
            store
                .record_or_replay(IdempotencyKey::new("other")?, "other")
                .is_err()
        );
        assert!(
            store
                .begin_or_replay::<String>(key, "request".to_string())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn slow_writer_preserves_the_full_receipt_lifetime() -> Result<(), Box<dyn std::error::Error>> {
        let mut store = IdempotencyStore::bounded(1, Duration::minutes(1));
        let key = IdempotencyKey::new("slow")?;
        store.begin_or_replay::<String>(key.clone(), "request".into())?;
        let entry = store
            .records
            .get_mut(key.as_str())
            .ok_or("missing reservation")?;
        entry.record.created_at -= Duration::minutes(2);
        store.complete(&key, &"receipt")?;
        assert_eq!(
            store
                .begin_or_replay::<String>(key, "request".into())?
                .as_deref(),
            Some("receipt")
        );
        Ok(())
    }

    #[test]
    fn writer_receipt_is_protected_until_expiry() -> Result<(), GatewayError> {
        let mut store = IdempotencyStore::bounded(2, Duration::hours(1));
        let key = IdempotencyKey::new("completed")?;
        store.begin_or_replay::<String>(key.clone(), "request".to_string())?;
        store.complete(&key, &"receipt")?;
        store.record_or_replay(IdempotencyKey::new("marker")?, "marker")?;
        store.begin_or_replay::<String>(IdempotencyKey::new("pending")?, "pending".to_string())?;
        assert!(
            store
                .begin_or_replay::<String>(IdempotencyKey::new("other")?, "other".to_string())
                .is_err()
        );
        assert_eq!(store.len(), 2);
        assert_eq!(
            store.begin_or_replay::<String>(key, "request".to_string())?,
            Some("receipt".to_string())
        );
        store.purge_expired(OffsetDateTime::now_utc() + Duration::hours(2));
        assert_eq!(store.len(), 1);
        store.begin_or_replay::<String>(IdempotencyKey::new("other")?, "other".to_string())?;
        Ok(())
    }

    #[test]
    fn unresolved_writer_attempt_cannot_be_retried() -> Result<(), GatewayError> {
        let mut store = IdempotencyStore::default();
        let key = IdempotencyKey::new("unresolved")?;
        assert!(
            store
                .begin_or_replay::<String>(key.clone(), "request".to_string())?
                .is_none()
        );
        assert!(
            store
                .begin_or_replay::<String>(key, "request".to_string())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn completed_receipt_is_replayed_and_conflicting_request_is_refused() -> Result<(), GatewayError>
    {
        let mut store = IdempotencyStore::default();
        let key = IdempotencyKey::new("completed")?;
        assert!(
            store
                .begin_or_replay::<String>(key.clone(), "request".to_string())?
                .is_none()
        );
        store.complete(&key, &"original-broker-receipt")?;
        assert_eq!(
            store.begin_or_replay::<String>(key.clone(), "request".to_string())?,
            Some("original-broker-receipt".to_string())
        );
        assert!(
            store
                .begin_or_replay::<String>(key, "different".to_string())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn unavailable_capacity_and_unreserved_receipts_do_not_create_entries()
    -> Result<(), GatewayError> {
        let key = IdempotencyKey::new("order")?;
        let mut store = IdempotencyStore::bounded(0, Duration::hours(1));
        assert_eq!(
            store
                .begin_or_replay::<String>(key.clone(), "request".into())
                .err()
                .map(|error| error.code),
            Some(ErrorCode::PaperIdempotencyConflict)
        );
        assert!(store.complete(&key, &"unreserved receipt").is_err());
        assert!(store.is_empty());
        Ok(())
    }

    #[test]
    fn serialization_failures_never_let_another_writer_in() -> Result<(), GatewayError> {
        let key = IdempotencyKey::new("order")?;
        let mut store = IdempotencyStore::default();
        let invalid = BTreeMap::from([(vec![1, 2], "invalid JSON map key")]);
        assert_eq!(
            stable_request_hash("submit", &invalid)
                .err()
                .map(|e| e.code),
            Some(ErrorCode::PaperIdempotencyConflict)
        );
        assert!(
            store
                .begin_or_replay::<String>(key.clone(), "request".into())?
                .is_none()
        );
        assert!(store.complete(&key, &invalid).is_err());
        assert!(
            store
                .begin_or_replay::<String>(key.clone(), "request".into())
                .is_err()
        );
        store.complete(&key, &"receipt")?;
        assert!(
            store
                .begin_or_replay::<u64>(key.clone(), "request".into())
                .is_err()
        );
        assert_eq!(
            store
                .begin_or_replay::<String>(key, "request".into())?
                .as_deref(),
            Some("receipt")
        );
        Ok(())
    }

    #[test]
    fn only_explicit_pre_dispatch_refusals_release_pending_keys() -> Result<(), GatewayError> {
        let key = IdempotencyKey::new("order")?;
        for (code, released) in [
            (ErrorCode::BrokerRequestNotSent, true),
            (ErrorCode::OrderValidationFailed, true),
            (ErrorCode::PaperTradingDisabled, true),
            (ErrorCode::LiveTradingDisabled, true),
            (ErrorCode::BrokerBackendUnavailable, false),
            (ErrorCode::BrokerCapabilityUnavailable, false),
            (ErrorCode::BrokerResponseInvalid, false),
            (ErrorCode::BrokerSessionRequired, false),
            (ErrorCode::AuditWriteFailed, false),
        ] {
            let mut store = IdempotencyStore::default();
            store.begin_or_replay::<String>(key.clone(), "request".into())?;
            let error = GatewayError::new(code, "writer failed", true, None);
            let result =
                IdempotencyStore::writer_result::<String>(Some(&mut store), &key, Err(error));
            assert_eq!(result.err().map(|error| error.code), Some(code));
            assert_eq!(store.is_empty(), released);
        }
        Ok(())
    }
}
