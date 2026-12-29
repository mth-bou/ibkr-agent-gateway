//! HMAC-SHA256 key material used to redact account identifiers in audit records.
//!
//! The key is constructed once at startup (either supplied via configuration or
//! generated as an ephemeral per-process secret) and shared with every code path
//! that derives an [`AccountIdHash`].

use super::redaction::hmac_sha256_hex;
use crate::internal::domain::{AccountIdHash, ErrorCode, GatewayError};
use ring::rand::{SecureRandom, SystemRandom};

/// Minimum length in bytes for an audit HMAC key.
pub const MIN_AUDIT_HMAC_KEY_BYTES: usize = 32;

/// Key material used to HMAC account identifiers before audit storage.
///
/// Construction requires at least 32 bytes of key material. The
/// type intentionally suppresses key material from [`std::fmt::Debug`] and
/// performs constant-time equality comparisons.
#[derive(Clone)]
pub struct AuditHmacKey(Vec<u8>);

impl AuditHmacKey {
    /// Constructs a key from caller-supplied bytes.
    ///
    /// Returns a configuration error when the byte slice is shorter than
    /// 32 bytes.
    pub fn new(bytes: impl Into<Vec<u8>>) -> Result<Self, GatewayError> {
        let bytes = bytes.into();
        if bytes.len() < MIN_AUDIT_HMAC_KEY_BYTES {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                format!("Audit HMAC key must be at least {MIN_AUDIT_HMAC_KEY_BYTES} bytes"),
                false,
                Some("Provide a 32-byte or longer random secret via configuration".to_string()),
            ));
        }
        Ok(Self(bytes))
    }

    /// Generates a fresh ephemeral key using the operating system RNG.
    ///
    /// Suitable for processes where audit hashes only need to be stable for the
    /// lifetime of the gateway (developer machines, CI, ephemeral containers).
    pub fn ephemeral() -> Result<Self, GatewayError> {
        Self::generate(|bytes| SystemRandom::new().fill(bytes))
    }

    fn generate(
        fill: impl FnOnce(&mut [u8]) -> Result<(), ring::error::Unspecified>,
    ) -> Result<Self, GatewayError> {
        let mut bytes = vec![0_u8; MIN_AUDIT_HMAC_KEY_BYTES];
        fill(&mut bytes).map_err(|_| {
            GatewayError::new(
                ErrorCode::AuditWriteFailed,
                "Failed to generate ephemeral audit HMAC key",
                true,
                Some("Retry gateway startup".to_string()),
            )
        })?;
        Ok(Self(bytes))
    }

    /// Computes the HMAC-SHA256 of `account_id` under this key.
    pub fn compute_account_id_hash(&self, account_id: &str) -> Result<AccountIdHash, GatewayError> {
        self.sign(account_id.as_bytes())
            .map(AccountIdHash::from_hash)
    }

    /// The same key authenticates redacted account references and audit links.
    pub(super) fn sign(&self, value: &[u8]) -> Result<String, GatewayError> {
        hmac_sha256_hex(&self.0, value).map_err(signing_error)
    }

    /// Returns the raw key bytes. Intentionally `pub(crate)`: only the audit
    /// module is allowed to introduce new HMAC use sites.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

fn signing_error(_: hmac::digest::InvalidLength) -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "Failed to compute audit HMAC",
        true,
        Some("Check the configured audit key".to_string()),
    )
}

impl std::fmt::Debug for AuditHmacKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditHmacKey")
            .field("len", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for AuditHmacKey {
    fn eq(&self, other: &Self) -> bool {
        constant_time_eq(&self.0, &other.0)
    }
}

impl Eq for AuditHmacKey {}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::{AuditHmacKey, MIN_AUDIT_HMAC_KEY_BYTES};
    use crate::internal::domain::ErrorCode;

    use super::GatewayError;

    fn sample_key() -> Result<AuditHmacKey, GatewayError> {
        AuditHmacKey::new(vec![0x42_u8; MIN_AUDIT_HMAC_KEY_BYTES])
    }

    #[test]
    fn rejects_keys_shorter_than_minimum() {
        for len in [0, 1, MIN_AUDIT_HMAC_KEY_BYTES - 1] {
            let result = AuditHmacKey::new(vec![0_u8; len]);
            assert!(matches!(result, Err(error) if error.code == ErrorCode::ConfigInvalid));
        }
    }

    #[test]
    fn rng_failure_cannot_publish_a_partially_initialized_key() {
        let generated = AuditHmacKey::generate(|buffer| {
            buffer[0] = 123;
            Err(ring::error::Unspecified)
        });
        assert!(
            matches!(generated,Err(e) if e.code == ErrorCode::AuditWriteFailed && e.retryable && !e.message.contains("123"))
        );
        let signing = super::signing_error(hmac::digest::InvalidLength);
        assert_eq!(signing.code, ErrorCode::AuditWriteFailed);
        assert_ne!(signing.user_action, None);
    }

    #[test]
    fn accepts_minimum_length_keys() -> Result<(), GatewayError> {
        assert_eq!(sample_key()?.as_bytes().len(), MIN_AUDIT_HMAC_KEY_BYTES);
        Ok(())
    }

    #[test]
    fn hash_is_deterministic_for_same_key_and_input() -> Result<(), GatewayError> {
        let key = sample_key()?;
        let first = key.compute_account_id_hash("DU1234567")?;
        assert_eq!(first, key.compute_account_id_hash("DU1234567")?);
        assert_ne!(first, key.compute_account_id_hash("DU1234568")?);
        Ok(())
    }

    #[test]
    fn different_keys_produce_different_hashes() -> Result<(), GatewayError> {
        let other = AuditHmacKey::new(vec![0xBB_u8; MIN_AUDIT_HMAC_KEY_BYTES])?;
        assert_ne!(
            sample_key()?.compute_account_id_hash("DU1234567")?,
            other.compute_account_id_hash("DU1234567")?
        );
        Ok(())
    }

    #[test]
    fn hash_does_not_leak_raw_account_id() -> Result<(), GatewayError> {
        let hash = sample_key()?.compute_account_id_hash("DU1234567")?;
        assert!(!hash.as_str().contains("DU1234567"));
        assert!(!hash.as_str().contains("fixture-hmac"));
        assert_eq!(hash.as_str().len(), 64);
        assert!(hash.as_str().chars().all(|c| c.is_ascii_hexdigit()));
        Ok(())
    }

    #[test]
    fn ephemeral_keys_are_distinct() -> Result<(), GatewayError> {
        assert_ne!(AuditHmacKey::ephemeral()?, AuditHmacKey::ephemeral()?);
        Ok(())
    }

    #[test]
    fn debug_does_not_expose_key_material() -> Result<(), GatewayError> {
        let key = sample_key()?;
        let rendered = format!("{key:?}");
        assert!(!rendered.contains("66")); // 0x42 = 66 decimal
        assert!(!rendered.contains("42"));
        Ok(())
    }
}
