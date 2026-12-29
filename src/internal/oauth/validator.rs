//! Bearer JWT validation for remote MCP.
//!
//! Production code paths accept only RS256 signatures over `kty=RSA` JWKS
//! material. Symmetric `kty=oct` keys and `HS256` signatures are compiled in
//! only with the `unstable-internal-test-support` feature so deterministic
//! tests can exercise the validator without an asymmetric signing harness.

use super::jwks::Jwks;
use crate::internal::config::remote_mcp::MAX_CLOCK_SKEW_SECONDS;
use crate::internal::domain::{AccountIdHash, ErrorCode, GatewayError};
use crate::internal::encoding::bytes_to_lower_hex;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use ring::signature;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::BTreeSet;
use time::OffsetDateTime;

type HmacSha256 = Hmac<Sha256>;

/// OAuth issuer validation config.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct OAuthIssuerConfig {
    /// Expected issuer.
    pub issuer: String,
    /// JWKS URL recorded for metadata/audit.
    pub jwks_url: String,
    /// Accepted audiences/resources.
    pub audiences: Vec<String>,
    /// Scopes that this gateway may grant remotely.
    pub allowed_scopes: Vec<String>,
    /// Clock skew in seconds.
    pub clock_skew_seconds: u64,
    /// Optional authorization server metadata URL.
    pub metadata_url: Option<String>,
    /// HMAC secret used only to hash token ids for audit.
    #[serde(skip_serializing)]
    pub token_id_hmac_secret: Vec<u8>,
}
impl std::fmt::Debug for OAuthIssuerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OAuthIssuerConfig")
            .field("token_id_hmac_secret", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// JWT claims used by remote MCP authorization.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OAuthTokenClaims {
    /// Subject.
    pub sub: String,
    /// Issuer.
    pub iss: String,
    /// Audience.
    pub aud: TokenAudience,
    /// Expiry as Unix timestamp.
    pub exp: i64,
    /// Not-before as Unix timestamp.
    pub nbf: Option<i64>,
    /// Issued-at as Unix timestamp.
    pub iat: Option<i64>,
    /// Space-delimited OAuth scopes.
    pub scope: Option<String>,
    /// Token id.
    pub jti: Option<String>,
    /// Optional tenant id.
    pub tenant_id: Option<String>,
}

/// JWT audience can be a string or an array.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TokenAudience {
    /// Single audience.
    Single(String),
    /// Multiple audiences.
    Multiple(Vec<String>),
}

impl TokenAudience {
    fn matched_audience<'a>(&'a self, allowed: &BTreeSet<String>) -> Option<&'a str> {
        match self {
            Self::Single(value) if allowed.contains(value) => Some(value.as_str()),
            Self::Single(_) => None,
            Self::Multiple(values) => values
                .iter()
                .find(|value| allowed.contains(*value))
                .map(String::as_str),
        }
    }
}

/// Validated remote token details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedOAuthToken {
    /// Claims.
    pub claims: OAuthTokenClaims,
    /// Matched audience.
    pub audience: String,
    /// Granted gateway scopes after intersecting with allowed scopes.
    pub granted_scopes: BTreeSet<String>,
    /// HMAC hash of `jti` when present.
    pub token_id_hash: Option<AccountIdHash>,
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: Option<String>,
    #[serde(
        default,
        rename = "crit",
        deserialize_with = "reject_critical_extensions"
    )]
    _crit: (),
}

// RFC 7515 §4.1.11 requires every critical extension to be understood. This
// verifier implements none, so even a malformed or null list must be refused.
fn reject_critical_extensions<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom("Unsupported critical JWS header"))
}

/// Precompiled OAuth verifier for remote MCP hot paths.
#[derive(Clone, Debug)]
pub struct PreparedOAuthVerifier {
    config: OAuthIssuerConfig,
    allowed_audiences: BTreeSet<String>,
    allowed_scopes: BTreeSet<String>,
    jwks: PreparedJwks,
}

impl PreparedOAuthVerifier {
    /// Prepares issuer config and JWKS key material once for repeated token validation.
    pub fn new(config: OAuthIssuerConfig, jwks: &Jwks) -> Result<Self, GatewayError> {
        if config.token_id_hmac_secret.len() < 32 {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "OAuth audit key requires at least 32 bytes",
                false,
                None,
            ));
        }
        let allowed_audiences = config.audiences.iter().cloned().collect();
        let allowed_scopes = config.allowed_scopes.iter().cloned().collect();
        let jwks = PreparedJwks::new(jwks)?;
        Ok(Self {
            config,
            allowed_audiences,
            allowed_scopes,
            jwks,
        })
    }

    /// Validates a bearer JWT and required gateway scope.
    pub fn validate_bearer_jwt(
        &self,
        token: &str,
        required_scope: Option<&str>,
        now: OffsetDateTime,
    ) -> Result<ValidatedOAuthToken, GatewayError> {
        let (header, claims, signing_input, signature) = decode_parts(token)?;
        verify_signature(&header, &self.jwks, signing_input, &signature)?;
        validate_claims(
            &claims,
            &self.config,
            &self.allowed_audiences,
            &self.allowed_scopes,
            required_scope,
            now,
        )
    }
}

#[derive(Clone, Debug)]
struct PreparedJwks {
    keys: Vec<PreparedJwk>,
}

impl PreparedJwks {
    fn new(jwks: &Jwks) -> Result<Self, GatewayError> {
        let mut keys = Vec::with_capacity(jwks.keys.len());
        for key in &jwks.keys {
            let material = match key.kty.as_str() {
                "RSA" => PreparedJwkMaterial::Rsa {
                    n: decode_required_key_material(key.n.as_deref(), "JWKS RSA modulus")?,
                    e: decode_required_key_material(key.e.as_deref(), "JWKS RSA exponent")?,
                },
                #[cfg(feature = "unstable-internal-test-support")]
                "oct" => PreparedJwkMaterial::Hmac {
                    secret: decode_required_key_material(
                        key.k.as_deref(),
                        "JWKS symmetric key material",
                    )?,
                },
                _ => continue,
            };
            keys.push(PreparedJwk {
                kid: key.kid.clone(),
                alg: key.alg.clone(),
                material,
            });
        }

        if keys.is_empty() {
            return Err(invalid_token(
                "JWKS does not contain supported key material",
            ));
        }

        Ok(Self { keys })
    }

    fn select_key(&self, kid: Option<&str>) -> Option<&PreparedJwk> {
        match kid {
            Some(kid) => self.keys.iter().find(|key| key.kid.as_deref() == Some(kid)),
            None if self.keys.len() == 1 => self.keys.first(),
            None => None,
        }
    }
}

#[derive(Clone, Debug)]
struct PreparedJwk {
    kid: Option<String>,
    alg: Option<String>,
    material: PreparedJwkMaterial,
}

#[derive(Clone, Debug)]
enum PreparedJwkMaterial {
    Rsa {
        n: Vec<u8>,
        e: Vec<u8>,
    },
    #[cfg(feature = "unstable-internal-test-support")]
    Hmac {
        secret: Vec<u8>,
    },
}

/// Validates a bearer JWT and required gateway scope.
pub fn validate_bearer_jwt(
    token: &str,
    config: &OAuthIssuerConfig,
    jwks: &Jwks,
    required_scope: Option<&str>,
    now: OffsetDateTime,
) -> Result<ValidatedOAuthToken, GatewayError> {
    PreparedOAuthVerifier::new(config.clone(), jwks)?.validate_bearer_jwt(
        token,
        required_scope,
        now,
    )
}

// An untrusted key hint may only influence when to re-read the configured JWKS.
// The verifier still checks the full original token, including its signature.
pub(crate) fn refresh_key_id(token: &str) -> Option<String> {
    let (header, _, _, signature) = decode_parts(token).ok()?;
    if signature.is_empty() {
        return None;
    }
    match header.alg.as_str() {
        "RS256" => {}
        #[cfg(feature = "unstable-internal-test-support")]
        "HS256" => {}
        _ => return None,
    }
    header.kid.filter(|kid| !kid.trim().is_empty())
}

fn decode_parts(token: &str) -> Result<(JwtHeader, OAuthTokenClaims, &str, Vec<u8>), GatewayError> {
    let Some((header_part, rest)) = token.split_once('.') else {
        return Err(invalid_token(
            "JWT must contain header, claims, and signature",
        ));
    };
    let Some((claims_part, signature_part)) = rest.split_once('.') else {
        return Err(invalid_token(
            "JWT must contain header, claims, and signature",
        ));
    };
    if signature_part.contains('.') {
        return Err(invalid_token(
            "JWT must contain header, claims, and signature",
        ));
    }
    let signing_input_len = header_part.len() + 1 + claims_part.len();
    let signing_input = &token[..signing_input_len];

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_part)
        .map_err(|_| invalid_token("JWT header is not valid base64url"))?;
    let claims_bytes = URL_SAFE_NO_PAD
        .decode(claims_part)
        .map_err(|_| invalid_token("JWT claims are not valid base64url"))?;
    let signature = URL_SAFE_NO_PAD
        .decode(signature_part)
        .map_err(|_| invalid_token("JWT signature is not valid base64url"))?;
    let header = serde_json::from_slice::<JwtHeader>(&header_bytes)
        .map_err(|_| invalid_token("JWT header is not valid JSON"))?;
    let claims = serde_json::from_slice::<OAuthTokenClaims>(&claims_bytes)
        .map_err(|_| invalid_token("JWT claims are not valid JSON"))?;

    Ok((header, claims, signing_input, signature))
}

fn verify_signature(
    header: &JwtHeader,
    jwks: &PreparedJwks,
    signing_input: &str,
    signature: &[u8],
) -> Result<(), GatewayError> {
    let key = jwks
        .select_key(header.kid.as_deref())
        .ok_or_else(|| invalid_token("JWT key id is not present in JWKS"))?;
    if key.alg.as_deref().is_some_and(|alg| alg != header.alg) {
        return Err(invalid_token("JWKS key algorithm does not match JWT"));
    }

    match (header.alg.as_str(), &key.material) {
        ("RS256", PreparedJwkMaterial::Rsa { n, e }) => {
            verify_rs256(n, e, signing_input, signature)
        }
        #[cfg(feature = "unstable-internal-test-support")]
        ("HS256", PreparedJwkMaterial::Hmac { secret }) => {
            verify_hs256(secret, signing_input, signature)
        }
        #[cfg(feature = "unstable-internal-test-support")]
        ("RS256" | "HS256", _) => Err(invalid_token("JWKS key type does not match JWT algorithm")),
        // In production builds, `PreparedJwkMaterial` only has the `Rsa` variant,
        // so the `("RS256", _)` arm above is provably unreachable. The catch-all
        // below still covers any other JWT `alg` value (including a hostile
        // `HS256` whose key material was filtered out at parse time).
        _ => Err(invalid_token("JWT signature algorithm is not supported")),
    }
}

#[cfg(feature = "unstable-internal-test-support")]
fn verify_hs256(secret: &[u8], signing_input: &str, signature: &[u8]) -> Result<(), GatewayError> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| invalid_token("JWKS key material is invalid"))?;
    mac.update(signing_input.as_bytes());
    mac.verify_slice(signature)
        .map_err(|_| invalid_token("JWT signature is invalid"))
}

fn verify_rs256(
    n: &[u8],
    e: &[u8],
    signing_input: &str,
    signature: &[u8],
) -> Result<(), GatewayError> {
    let public_key = signature::RsaPublicKeyComponents { n, e };
    public_key
        .verify(
            &signature::RSA_PKCS1_2048_8192_SHA256,
            signing_input.as_bytes(),
            signature,
        )
        .map_err(|_| invalid_token("JWT signature is invalid"))
}

fn validate_claims(
    claims: &OAuthTokenClaims,
    config: &OAuthIssuerConfig,
    allowed_audiences: &BTreeSet<String>,
    allowed_scopes: &BTreeSet<String>,
    required_scope: Option<&str>,
    now: OffsetDateTime,
) -> Result<ValidatedOAuthToken, GatewayError> {
    if claims.iss != config.issuer {
        return Err(GatewayError::new(
            ErrorCode::AuthInvalidIssuer,
            "JWT issuer is not allowed",
            false,
            Some("Use a token from the configured issuer".to_string()),
        ));
    }

    let audience = claims
        .aud
        .matched_audience(allowed_audiences)
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::AuthInvalidAudience,
                "JWT audience/resource is not allowed",
                false,
                Some("Request a token for this gateway resource".to_string()),
            )
        })?
        .to_string();

    // Defence in depth: even if a malformed config slipped past validation,
    // clamp the skew here so a `u64::MAX` value cannot disable expiry.
    let clamped_skew = config.clock_skew_seconds.min(MAX_CLOCK_SKEW_SECONDS);
    let skew = i64::try_from(clamped_skew).unwrap_or(i64::MAX);
    let now_unix = now.unix_timestamp();
    // RFC 7519 §4.1.4 requires the current instant to precede the cutoff.
    if claims.exp.saturating_add(skew) <= now_unix {
        return Err(GatewayError::new(
            ErrorCode::AuthTokenExpired,
            "JWT is expired",
            false,
            Some("Refresh the MCP access token".to_string()),
        ));
    }
    if claims
        .nbf
        .is_some_and(|not_before| not_before.saturating_sub(skew) > now_unix)
    {
        return Err(invalid_token("JWT is not valid yet"));
    }

    let granted_scopes = claims
        .scope
        .as_deref()
        .unwrap_or_default()
        // RFC 6749 §3.3 uses ASCII SP. Other whitespace must not create grants.
        .split(' ')
        .filter(|scope| allowed_scopes.contains(*scope))
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>();

    if let Some(required_scope) = required_scope
        && !granted_scopes.contains(required_scope)
    {
        return Err(GatewayError::new(
            ErrorCode::AuthMissingScope,
            format!("Missing required scope: {required_scope}"),
            false,
            Some("Request a token with the required gateway scope".to_string()),
        ));
    }

    let token_id_hash = claims
        .jti
        .as_deref()
        .map(|jti| hmac_identifier(&config.token_id_hmac_secret, jti))
        .transpose()?
        .map(AccountIdHash::from_hash);

    Ok(ValidatedOAuthToken {
        claims: claims.clone(),
        audience,
        granted_scopes,
        token_id_hash,
    })
}

fn decode_required_key_material(value: Option<&str>, label: &str) -> Result<Vec<u8>, GatewayError> {
    let Some(value) = value else {
        return Err(invalid_token(&format!("{label} is missing")));
    };
    URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| invalid_token(&format!("{label} is not valid base64url")))
}

fn hmac_identifier(secret: &[u8], value: &str) -> Result<String, GatewayError> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| invalid_token("Token hash key is invalid"))?;
    mac.update(value.as_bytes());
    let bytes = mac.finalize().into_bytes();
    Ok(bytes_to_lower_hex(&bytes))
}

fn invalid_token(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::AuthTokenInvalid,
        message,
        false,
        Some("Provide a valid bearer token".to_string()),
    )
}

#[cfg(all(test, feature = "unstable-internal-test-support"))]
mod verifier_boundaries {
    use super::*;
    use crate::internal::oauth::jwks::Jwk;
    use serde_json::json;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    fn key() -> Jwk {
        Jwk {
            kid: Some("fixture".into()),
            kty: "oct".into(),
            alg: Some("HS256".into()),
            k: Some(URL_SAFE_NO_PAD.encode(b"fixture-only-key")),
            n: None,
            e: None,
        }
    }
    fn config() -> OAuthIssuerConfig {
        OAuthIssuerConfig {
            issuer: "https://issuer.example/".into(),
            jwks_url: "https://issuer.example/jwks".into(),
            audiences: vec!["gateway".into()],
            allowed_scopes: vec!["ibkr:health:read".into()],
            clock_skew_seconds: 0,
            metadata_url: None,
            token_id_hmac_secret: b"fixture-hash-synthetic-only-0123456789".to_vec(),
        }
    }
    fn claims() -> serde_json::Value {
        json!({"sub":"fixture","iss":"https://issuer.example/","aud":["other","gateway"],"exp":4102444800i64,"scope":"ibkr:health:read unknown:scope"})
    }
    fn token(
        header: serde_json::Value,
        claims: serde_json::Value,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?)
        );
        let mut mac = HmacSha256::new_from_slice(b"fixture-only-key")?;
        mac.update(signed.as_bytes());
        Ok(format!(
            "{signed}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        ))
    }
    #[test]
    fn only_a_supported_well_formed_jwt_can_hint_at_key_rotation() -> TestResult {
        let jwt = token(json!({"alg":"RS256","kid":"rotated"}), claims())?;
        assert_eq!(refresh_key_id(&jwt).as_deref(), Some("rotated"));
        let (signed_part, _) = jwt.rsplit_once('.').ok_or("signature")?;
        assert!(refresh_key_id(&format!("{signed_part}.")).is_none());
        assert!(refresh_key_id("invalid.jwt.parts").is_none());
        for header in [
            json!({"alg":"RS256"}),
            json!({"alg":"RS256","kid":" "}),
            json!({"alg":"none","kid":"rotated"}),
            json!({"alg":"RS256","kid":"rotated","crit":["other"]}),
        ] {
            assert!(refresh_key_id(&token(header, claims())?).is_none());
        }
        let old_keys = Jwks { keys: vec![key()] };
        let jwt = token(json!({"alg":"HS256","kid":"rotated"}), claims())?;
        let now = OffsetDateTime::now_utc();
        assert!(validate_bearer_jwt(&jwt, &config(), &old_keys, None, now).is_err());
        let mut new_keys = old_keys;
        new_keys.keys[0].kid = refresh_key_id(&jwt);
        validate_bearer_jwt(&jwt, &config(), &new_keys, None, now)?;
        new_keys.keys[0].k = Some(URL_SAFE_NO_PAD.encode(b"different-key"));
        assert!(validate_bearer_jwt(&jwt, &config(), &new_keys, None, now).is_err());
        Ok(())
    }

    #[test]
    fn only_ascii_space_separates_oauth_scopes() -> TestResult {
        let verifier = PreparedOAuthVerifier::new(config(), &Jwks { keys: vec![key()] })?;
        let now = OffsetDateTime::now_utc();
        let required = "ibkr:health:read";
        for separator in ["\t", "\n", "\u{a0}", "\u{2003}"] {
            let mut payload = claims();
            payload["scope"] = json!(format!("unknown{separator}{required}"));
            let jwt = token(json!({"alg": "HS256"}), payload)?;
            assert!(
                verifier
                    .validate_bearer_jwt(&jwt, None, now)?
                    .granted_scopes
                    .is_empty()
            );
            assert_eq!(
                verifier
                    .validate_bearer_jwt(&jwt, Some(required), now)
                    .err()
                    .map(|e| e.code),
                Some(ErrorCode::AuthMissingScope)
            );
        }
        Ok(())
    }

    #[test]
    fn expiry_is_exclusive_with_and_without_clock_skew() -> TestResult {
        let expires = 1_800_000_000;
        let mut payload = claims();
        payload["exp"] = json!(expires);
        let jwt = token(json!({"alg": "HS256"}), payload)?;
        for skew in [0, 30] {
            let mut cfg = config();
            cfg.clock_skew_seconds = skew;
            let verifier = PreparedOAuthVerifier::new(cfg, &Jwks { keys: vec![key()] })?;
            let cutoff = OffsetDateTime::from_unix_timestamp(expires + i64::try_from(skew)?)?;
            verifier.validate_bearer_jwt(&jwt, None, cutoff - time::Duration::SECOND)?;
            assert_eq!(
                verifier
                    .validate_bearer_jwt(&jwt, None, cutoff)
                    .err()
                    .map(|e| e.code),
                Some(ErrorCode::AuthTokenExpired)
            );
        }
        Ok(())
    }

    #[test]
    fn jwt_rejects_unhandled_critical_headers_but_allows_optional_metadata() -> TestResult {
        let verifier = PreparedOAuthVerifier::new(config(), &Jwks { keys: vec![key()] })?;
        let header = json!({"alg": "HS256", "custom": true});
        let now = OffsetDateTime::now_utc();
        verifier.validate_bearer_jwt(&token(header.clone(), claims())?, None, now)?;
        for crit in [json!(["custom"]), json!([]), json!(null)] {
            let mut required = header.clone();
            required["crit"] = crit;
            let jwt = token(required, claims())?;
            assert_eq!(
                verifier
                    .validate_bearer_jwt(&jwt, None, now)
                    .err()
                    .map(|e| e.code),
                Some(ErrorCode::AuthTokenInvalid)
            );
        }
        Ok(())
    }

    #[test]
    fn jwt_decoder_rejects_every_malformed_segment_without_panicking() -> TestResult {
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims())?);
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256"}"#);
        for malformed in [
            "".to_string(),
            "a.b".into(),
            "a.b.c.d".into(),
            format!("*.{claims}.AA"),
            format!("{header}.*.AA"),
            format!("{header}.{claims}.*"),
            format!("eA.{claims}.AA"),
            format!("{header}.eA.AA"),
        ] {
            assert_eq!(
                decode_parts(&malformed).err().map(|e| e.code),
                Some(ErrorCode::AuthTokenInvalid)
            );
        }
        Ok(())
    }
    #[test]
    fn prepared_keys_refuse_missing_invalid_unsupported_or_ambiguous_material() -> TestResult {
        let mut weak_config = config();
        weak_config.token_id_hmac_secret.truncate(31);
        assert_eq!(
            PreparedOAuthVerifier::new(weak_config, &Jwks { keys: vec![key()] })
                .err()
                .map(|error| error.code),
            Some(ErrorCode::ConfigInvalid)
        );
        let mut missing = key();
        missing.k = None;
        let mut malformed = key();
        malformed.k = Some("*".into());
        let mut unsupported = key();
        unsupported.kty = "EC".into();
        let mut rsa = key();
        rsa.kty = "RSA".into();
        rsa.n = Some("AQAB".into());
        rsa.e = None;
        for key in [missing, malformed, unsupported, rsa] {
            assert!(PreparedOAuthVerifier::new(config(), &Jwks { keys: vec![key] }).is_err());
        }
        let now = OffsetDateTime::now_utc();
        let mut duplicate = key();
        duplicate.kid = Some("other".into());
        let verifier = PreparedOAuthVerifier::new(
            config(),
            &Jwks {
                keys: vec![key(), duplicate],
            },
        )?;
        for header in [
            json!({"alg":"HS256"}),
            json!({"alg":"HS256","kid":"absent"}),
        ] {
            assert!(
                verifier
                    .validate_bearer_jwt(&token(header, claims())?, None, now)
                    .is_err()
            );
        }
        let mut mismatched = key();
        mismatched.alg = Some("RS256".into());
        assert!(
            validate_bearer_jwt(
                &token(json!({"alg":"HS256","kid":"fixture"}), claims())?,
                &config(),
                &Jwks {
                    keys: vec![mismatched]
                },
                None,
                now
            )
            .is_err()
        );
        // Even when the JWK omits alg the validator still enforces the key type.
        let mut unspecified = key();
        unspecified.alg = None;
        let keys = Jwks {
            keys: vec![unspecified],
        };
        for algorithm in ["RS256", "none"] {
            assert!(
                validate_bearer_jwt(
                    &token(json!({"alg":algorithm,"kid":"fixture"}), claims())?,
                    &config(),
                    &keys,
                    None,
                    now
                )
                .is_err()
            );
        }
        Ok(())
    }
    #[test]
    fn claims_intersect_scopes_support_multiple_audiences_and_refuse_future_validity() -> TestResult
    {
        let header = json!({"alg":"HS256","kid":"fixture"});
        let now = OffsetDateTime::now_utc();
        let jwks = Jwks { keys: vec![key()] };
        let valid = validate_bearer_jwt(
            &token(header.clone(), claims())?,
            &config(),
            &jwks,
            Some("ibkr:health:read"),
            now,
        )?;
        assert_eq!(valid.audience, "gateway");
        assert_eq!(valid.granted_scopes.len(), 1);
        assert!(valid.token_id_hash.is_none());
        let mut future = claims();
        future["nbf"] = json!(now.unix_timestamp() + 600);
        assert!(
            validate_bearer_jwt(&token(header.clone(), future)?, &config(), &jwks, None, now)
                .is_err()
        );
        let mut wrong = claims();
        wrong["aud"] = json!(["wrong", "other"]);
        assert_eq!(
            validate_bearer_jwt(&token(header.clone(), wrong)?, &config(), &jwks, None, now)
                .err()
                .map(|e| e.code),
            Some(ErrorCode::AuthInvalidAudience)
        );
        let mut absent = claims();
        absent
            .as_object_mut()
            .ok_or("claims object")?
            .remove("scope");
        assert!(
            validate_bearer_jwt(&token(header, absent)?, &config(), &jwks, None, now)?
                .granted_scopes
                .is_empty()
        );
        Ok(())
    }
}
