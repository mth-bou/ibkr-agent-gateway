//! Paper order idempotency models.

use crate::internal::domain::{ErrorCode, GatewayError};
use crate::internal::encoding::bytes_to_lower_hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use time::{Duration, OffsetDateTime};

const DEFAULT_MAX_RECORDS: usize = 10_000;
const DEFAULT_TTL: Duration = Duration::hours(24);

/// Idempotency key for paper submit/cancel requests.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct IdempotencyKey(String);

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

/// In-memory idempotency store for local paper workflow tests and adapters.
#[derive(Clone, Debug)]
pub struct IdempotencyStore {
    records: BTreeMap<String, IdempotencyRecord>,
    max_records: usize,
    ttl: Duration,
    results: BTreeMap<String, serde_json::Value>,
}

impl IdempotencyStore {
    /// Creates a bounded in-memory idempotency store.
    #[must_use]
    pub const fn bounded(max_records: usize, ttl: Duration) -> Self {
        Self {
            records: BTreeMap::new(),
            results: BTreeMap::new(),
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
        let now = OffsetDateTime::now_utc();
        self.purge_expired(now);

        let request_hash = request_hash.into();
        if let Some(existing) = self.records.get(key.as_str()) {
            if existing.request_hash == request_hash {
                return Ok(IdempotencyDecision::Replayed);
            }
            return Err(GatewayError::new(
                ErrorCode::PaperIdempotencyConflict,
                "Idempotency key conflicts with a previous request",
                false,
                Some("Use a new idempotency key for a different request".to_string()),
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
            self.evict_oldest();
        }

        self.records.insert(
            key.as_str().to_string(),
            IdempotencyRecord {
                key,
                request_hash,
                result_hash: None,
                created_at: now,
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
        match self.record_or_replay(key.clone(), request_hash)? {
            IdempotencyDecision::New => Ok(None),
            IdempotencyDecision::Replayed => {
                let payload = self.results.get(key.as_str()).ok_or_else(|| {
                    GatewayError::new(
                        ErrorCode::PaperIdempotencyConflict,
                        "Previous writer attempt is unresolved; refusing another broker call",
                        false,
                        Some(
                            "Reconcile broker state before retrying an unresolved operation"
                                .to_string(),
                        ),
                    )
                })?;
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
        if let Some(record) = self.records.get_mut(key.as_str()) {
            record.result_hash = Some(stable_request_hash("receipt", result)?);
            self.results.insert(key.as_str().to_string(), payload);
        }
        Ok(())
    }

    fn purge_expired(&mut self, now: OffsetDateTime) {
        let ttl = self.ttl;
        self.records
            .retain(|_, record| now - record.created_at <= ttl);
        self.results.retain(|key, _| self.records.contains_key(key));
    }

    fn evict_oldest(&mut self) {
        let Some(oldest_key) = self
            .records
            .iter()
            .min_by_key(|(_, record)| record.created_at)
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        self.records.remove(&oldest_key);
        self.results.remove(&oldest_key);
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
}
