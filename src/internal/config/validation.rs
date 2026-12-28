//! Configuration validation helpers.

use crate::internal::domain::{ErrorCode, GatewayError};
use url::Url;

/// Validates that TLS bypass is only accepted for localhost CP Gateway URLs.
pub fn validate_tls_bypass_localhost_only(
    base_url: &Url,
    verify_tls: bool,
) -> Result<(), GatewayError> {
    let local = match base_url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !base_url.has_host()
        || !(base_url.scheme() == "https" || (local && base_url.scheme() == "http"))
        || !base_url.username().is_empty()
        || base_url.password().is_some()
        || base_url.query().is_some()
        || base_url.fragment().is_some()
    {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Client Portal requires HTTPS outside loopback and a base URL without credentials, query or fragment",
            false,
            None,
        ));
    }
    if verify_tls || local {
        Ok(())
    } else {
        Err(GatewayError::new(
            ErrorCode::ConfigTlsBypassNonLocalhost,
            "TLS verification can only be disabled for localhost Client Portal Gateway URLs",
            false,
            Some("Enable TLS verification or use a localhost broker base URL".to_string()),
        ))
    }
}
