//! Remote MCP HTTP auth enforcement.

use super::{
    http_server::HttpMcpResponse,
    oauth_metadata::{protected_resource_metadata, protected_resource_metadata_url},
    session::HttpMcpSessionIds,
};
use crate::internal::auth::{OAuthContextInput, RemoteAuthContext, remote_auth_context_from_input};
use crate::internal::config::RemoteMcpConfig;
use crate::internal::domain::{ErrorCode, GatewayError};
use crate::internal::oauth::{Jwks, OAuthIssuerConfig, PreparedOAuthVerifier};
use serde_json::json;
use std::collections::BTreeMap;
use time::OffsetDateTime;

/// Prepared remote MCP auth state for repeated HTTP requests.
#[derive(Clone, Debug)]
pub struct RemoteMcpAuthVerifier {
    verifier: PreparedOAuthVerifier,
}

impl RemoteMcpAuthVerifier {
    /// Builds a prepared verifier from fail-closed remote MCP config and JWKS.
    pub fn new(config: &RemoteMcpConfig, jwks: &Jwks) -> Result<Self, GatewayError> {
        let oauth_config = oauth_issuer_config(config)?;
        let verifier = PreparedOAuthVerifier::new(oauth_config, jwks)?;
        Ok(Self { verifier })
    }
}

/// Authorizes a remote MCP request before tool execution.
pub fn authorize_remote_request(
    config: &RemoteMcpConfig,
    jwks: &Jwks,
    headers: &BTreeMap<String, String>,
    required_scope: &str,
) -> Result<RemoteAuthContext, HttpMcpResponse> {
    let verifier = RemoteMcpAuthVerifier::new(config, jwks)
        .map_err(|error| auth_error_response(config, error))?;
    authorize_remote_request_with_verifier(config, &verifier, headers, required_scope)
}

/// Authorizes a remote MCP request using precompiled auth state.
pub fn authorize_remote_request_with_verifier(
    config: &RemoteMcpConfig,
    verifier: &RemoteMcpAuthVerifier,
    headers: &BTreeMap<String, String>,
    required_scope: &str,
) -> Result<RemoteAuthContext, HttpMcpResponse> {
    authorize_remote_request_with_optional_scope(config, verifier, headers, Some(required_scope))
}

/// Authorizes a remote MCP request without requiring one specific scope.
///
/// Use this for JSON-RPC methods such as `initialize` and `tools/list`, where
/// the server needs the validated token's whole granted-scope set before it can
/// decide which tools to show.
pub fn authorize_remote_request_without_required_scope(
    config: &RemoteMcpConfig,
    verifier: &RemoteMcpAuthVerifier,
    headers: &BTreeMap<String, String>,
) -> Result<RemoteAuthContext, HttpMcpResponse> {
    authorize_remote_request_with_optional_scope(config, verifier, headers, None)
}

fn authorize_remote_request_with_optional_scope(
    config: &RemoteMcpConfig,
    verifier: &RemoteMcpAuthVerifier,
    headers: &BTreeMap<String, String>,
    required_scope: Option<&str>,
) -> Result<RemoteAuthContext, HttpMcpResponse> {
    let token = require_bearer_token(config, headers)?;
    let validated = verifier
        .verifier
        .validate_bearer_jwt(token, required_scope, OffsetDateTime::now_utc())
        .map_err(|error| auth_error_response(config, error))?;
    let session_ids = HttpMcpSessionIds::from_headers(headers);
    let expires_at = OffsetDateTime::from_unix_timestamp(validated.claims.exp)
        .map_err(|_| auth_error_response(config, invalid_time()))?;

    remote_auth_context_from_input(OAuthContextInput {
        subject: validated.claims.sub,
        issuer: validated.claims.iss,
        audience: validated.audience,
        scopes: validated.granted_scopes,
        expires_at,
        token_id_hash: validated.token_id_hash,
        request_id: session_ids.request_id,
        session_id: session_ids.session_id,
    })
    .map_err(|error| auth_error_response(config, error))
}

fn oauth_issuer_config(config: &RemoteMcpConfig) -> Result<OAuthIssuerConfig, GatewayError> {
    let issuer = config.issuer.as_ref().ok_or_else(|| {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Remote MCP issuer is not configured",
            false,
            Some("Configure remote_mcp.issuer".to_string()),
        )
    })?;
    let jwks_url = config.jwks_url.as_ref().ok_or_else(|| {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Remote MCP JWKS URL is not configured",
            false,
            Some("Configure remote_mcp.jwks_url".to_string()),
        )
    })?;
    let token_id_hmac_secret = config
        .token_id_hmac_secret
        .as_deref()
        .filter(|secret| secret.trim().len() >= 32)
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Remote MCP token id HMAC secret requires at least 32 bytes",
                false,
                Some("Configure remote_mcp.token_id_hmac_secret from a secret store".to_string()),
            )
        })?;

    Ok(OAuthIssuerConfig {
        issuer: issuer.to_string(),
        jwks_url: jwks_url.to_string(),
        audiences: config.audiences.clone(),
        allowed_scopes: config.allowed_scopes.clone(),
        clock_skew_seconds: config.clock_skew_seconds,
        metadata_url: config.metadata_url.as_ref().map(ToString::to_string),
        token_id_hmac_secret: token_id_hmac_secret.as_bytes().to_vec(),
    })
}

/// Checks for a structurally complete Bearer JWT before fetching verification keys.
/// This does not authenticate the token; signature and claim checks remain mandatory.
pub fn require_bearer_token<'a>(
    config: &RemoteMcpConfig,
    headers: &'a BTreeMap<String, String>,
) -> Result<&'a str, HttpMcpResponse> {
    let token =
        bearer_token(headers).ok_or_else(|| auth_error_response(config, missing_token()))?;
    let mut segments = token.split('.');
    if !(0..3).all(|_| segments.next().is_some_and(|part| !part.is_empty()))
        || segments.next().is_some()
    {
        return Err(auth_error_response(
            config,
            GatewayError::new(
                ErrorCode::AuthTokenInvalid,
                "JWT must contain header, claims, and signature",
                false,
                None,
            ),
        ));
    }
    Ok(token)
}

fn bearer_token(headers: &BTreeMap<String, String>) -> Option<&str> {
    let mut credentials = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"));
    let (_, value) = credentials.next()?;
    if credentials.next().is_some() {
        return None;
    }
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    // RFC 6750 allows one or more SP bytes after the case-insensitive scheme.
    // Whitespace inside a credential is never a second token or a separator.
    let token = token.trim_start_matches(' ');
    (!token.is_empty() && !token.bytes().any(|byte| byte.is_ascii_whitespace())).then_some(token)
}

pub(super) fn auth_error_response(
    config: &RemoteMcpConfig,
    error: GatewayError,
) -> HttpMcpResponse {
    let status = match error.code {
        ErrorCode::AuthMissingScope => 403,
        ErrorCode::AuthTokenMissing
        | ErrorCode::AuthTokenInvalid
        | ErrorCode::AuthTokenExpired
        | ErrorCode::AuthInvalidIssuer
        | ErrorCode::AuthInvalidAudience => 401,
        ErrorCode::ConfigInvalid => 500,
        ErrorCode::BrokerBackendUnavailable => 503,
        _ => 401,
    };
    let response = HttpMcpResponse::json(
        status,
        json!({
            "error": error.code,
            "message": auth_response_message(status),
            "oauth_protected_resource": protected_resource_metadata(config)
        }),
    );
    with_resource_metadata_challenge(config, response)
}

/// Adds one canonical discovery challenge to unauthorized responses.
pub(crate) fn with_resource_metadata_challenge(
    config: &RemoteMcpConfig,
    mut response: HttpMcpResponse,
) -> HttpMcpResponse {
    if response.status == 401 {
        let metadata = match protected_resource_metadata_url(config) {
            Ok(url) => url,
            Err(_) => {
                return HttpMcpResponse::json(
                    500,
                    json!({
                        "error": ErrorCode::ConfigInvalid,
                        "message": auth_response_message(500),
                    }),
                );
            }
        };
        response.headers.insert(
            "www-authenticate".to_string(),
            format!("Bearer resource_metadata=\"{metadata}\""),
        );
    }
    response
}

const fn auth_response_message(status: u16) -> &'static str {
    match status {
        401 => "Authentication failed",
        403 => "Authorization failed",
        503 => "Authentication service unavailable",
        _ => "Remote MCP authentication could not be completed",
    }
}

fn missing_token() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuthTokenMissing,
        "Bearer token is required",
        false,
        Some("Send Authorization: Bearer <token>".to_string()),
    )
}

fn invalid_time() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuthTokenInvalid,
        "JWT expiry timestamp is invalid",
        false,
        Some("Use a token with a valid exp claim".to_string()),
    )
}

#[test]
fn unavailable_auth_service_does_not_expose_internal_diagnostics_or_challenge() {
    let response = auth_error_response(
        &RemoteMcpConfig::default(),
        GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "internal-service-name",
            true,
            Some("internal-action".into()),
        ),
    );
    assert_eq!(response.status, 503);
    assert_eq!(
        response.body["message"],
        "Authentication service unavailable"
    );
    assert!(!response.body.to_string().contains("internal-"));
    assert!(!response.headers.contains_key("www-authenticate"));
}
