//! JWKS and authorization-server metadata discovery.

use crate::internal::domain::{ErrorCode, GatewayError};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration as StdDuration};
use time::{Duration, OffsetDateTime};
use url::Url;

const DEFAULT_TIMEOUT: StdDuration = StdDuration::from_secs(5);
const DEFAULT_MAX_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_CACHE_TTL: Duration = Duration::minutes(10);
const MIN_KEY_REFRESH_INTERVAL: Duration = Duration::seconds(30);

/// One JSON Web Key.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Jwk {
    /// Key id.
    pub kid: Option<String>,
    /// Key type. Production OIDC uses `RSA`; `oct` remains for deterministic local tests.
    pub kty: String,
    /// Algorithm.
    pub alg: Option<String>,
    /// Base64url-encoded symmetric key material for `oct` keys.
    pub k: Option<String>,
    /// Base64url-encoded RSA modulus for `RSA` keys.
    pub n: Option<String>,
    /// Base64url-encoded RSA public exponent for `RSA` keys.
    pub e: Option<String>,
}

/// JSON Web Key Set.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Jwks {
    /// Keys.
    pub keys: Vec<Jwk>,
}

impl Jwks {
    /// Selects a key by `kid`, or the only key when no `kid` is present.
    #[must_use]
    pub fn select_key(&self, kid: Option<&str>) -> Option<&Jwk> {
        match kid {
            Some(kid) => self.keys.iter().find(|key| key.kid.as_deref() == Some(kid)),
            None if self.keys.len() == 1 => self.keys.first(),
            None => None,
        }
    }
}

/// HTTP client for bounded JWKS discovery.
#[derive(Clone, Debug)]
pub struct JwksHttpClient {
    http: reqwest::Client,
    max_body_bytes: usize,
}

impl JwksHttpClient {
    /// Builds the bounded HTTPS client without falling back to unrestricted defaults.
    pub fn with_defaults() -> Result<Self, GatewayError> {
        Self::new(DEFAULT_TIMEOUT, DEFAULT_MAX_BODY_BYTES)
    }

    /// Builds a JWKS client with request timeout and maximum response size.
    ///
    /// Redirects are disabled to prevent a malicious or misconfigured JWKS host
    /// from pivoting requests to internal endpoints (e.g. cloud metadata at
    /// `169.254.169.254`).
    pub fn new(timeout: StdDuration, max_body_bytes: usize) -> Result<Self, GatewayError> {
        let http = reqwest::Client::builder()
            .https_only(true)
            .timeout(timeout)
            .connect_timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| jwks_error("Unable to initialize JWKS HTTP client"))?;

        Ok(Self {
            http,
            max_body_bytes,
        })
    }

    /// Fetches and parses a JWKS document with status and size checks.
    ///
    /// Rejects non-HTTPS URLs before issuing the request as defence in depth
    /// against misconfigured discovery endpoints.
    pub async fn fetch(&self, url: &Url) -> Result<Jwks, GatewayError> {
        if url.scheme() != "https"
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(jwks_error(
                "JWKS requires HTTPS without credentials or fragment",
            ));
        }
        let response = self
            .http
            .get(url.as_str())
            .send()
            .await
            .map_err(|_| jwks_error("Unable to fetch JWKS"))?;
        self.parse_response(response).await
    }

    async fn parse_response(&self, response: reqwest::Response) -> Result<Jwks, GatewayError> {
        // A redirect may still have a body even when following it is disabled.
        // Only a complete response to the unconditional GET can supply keys.
        if response.status() != reqwest::StatusCode::OK {
            return Err(jwks_error("JWKS endpoint returned an unsuccessful status"));
        }

        let bytes = read_bounded_jwks_body(response, self.max_body_bytes).await?;

        serde_json::from_slice::<Jwks>(&bytes).map_err(|_| jwks_error("Unable to parse JWKS"))
    }
}

async fn read_bounded_jwks_body(
    mut response: reqwest::Response,
    max_body_bytes: usize,
) -> Result<Vec<u8>, GatewayError> {
    if response
        .content_length()
        .is_some_and(|length| length > max_body_bytes as u64)
    {
        return Err(jwks_error("JWKS response body is too large"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| jwks_error("Unable to read JWKS response body"))?
    {
        if chunk.len() > max_body_bytes.saturating_sub(bytes.len()) {
            return Err(jwks_error("JWKS response body is too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Clone, Debug)]
struct CachedJwks {
    jwks: Jwks,
    fetched_at: OffsetDateTime,
    last_attempt: OffsetDateTime,
}

impl CachedJwks {
    fn fresh(&self, now: OffsetDateTime, ttl: Duration) -> bool {
        now - self.fetched_at <= ttl
    }
}

/// In-memory JWKS cache keyed by endpoint URL.
#[derive(Clone, Debug)]
pub struct JwksCache {
    ttl: Duration,
    entries: BTreeMap<String, CachedJwks>,
}

impl JwksCache {
    /// Creates a cache with the provided TTL.
    #[must_use]
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: BTreeMap::new(),
        }
    }

    /// Stores a JWKS document at a fetch time.
    pub fn insert(&mut self, url: &Url, jwks: Jwks, now: OffsetDateTime) {
        self.entries.insert(
            url.to_string(),
            CachedJwks {
                jwks,
                fetched_at: now,
                last_attempt: now,
            },
        );
    }

    /// Returns a cached JWKS document when it is still within TTL.
    #[must_use]
    pub fn get_cached(&self, url: &Url, now: OffsetDateTime) -> Option<&Jwks> {
        let cached = self.entries.get(url.as_str())?;
        cached.fresh(now, self.ttl).then_some(&cached.jwks)
    }

    /// Returns a cached JWKS document or fetches and stores a fresh one.
    pub async fn get_or_fetch(
        &mut self,
        client: &JwksHttpClient,
        url: &Url,
        now: OffsetDateTime,
    ) -> Result<Jwks, GatewayError> {
        self.get_or_fetch_for_key(client, url, now, None).await
    }

    pub(crate) async fn get_or_fetch_for_key(
        &mut self,
        client: &JwksHttpClient,
        url: &Url,
        now: OffsetDateTime,
        kid: Option<&str>,
    ) -> Result<Jwks, GatewayError> {
        self.cached_or_refresh(url, now, kid, client.fetch(url))
            .await
    }

    async fn cached_or_refresh(
        &mut self,
        url: &Url,
        now: OffsetDateTime,
        kid: Option<&str>,
        fetch: impl Future<Output = Result<Jwks, GatewayError>>,
    ) -> Result<Jwks, GatewayError> {
        if let Some(cached) = self.entries.get_mut(url.as_str())
            && cached.fresh(now, self.ttl)
        {
            // A token's unverified kid can request a refresh only for this
            // configured endpoint. Never cache or rate-limit by attacker input.
            if now - cached.last_attempt < MIN_KEY_REFRESH_INTERVAL
                || kid.is_none()
                || cached.jwks.select_key(kid).is_some()
            {
                return Ok(cached.jwks.clone());
            }
            // Failed or cancelled refreshes consume the same budget without
            // extending the lifetime of the last successful response.
            cached.last_attempt = now;
        }
        let jwks = fetch.await?;
        self.insert(url, jwks.clone(), now);
        Ok(jwks)
    }
}

impl Default for JwksCache {
    fn default() -> Self {
        Self::with_ttl(DEFAULT_CACHE_TTL)
    }
}

/// Fetches JWKS from an endpoint.
pub async fn fetch_jwks(url: &Url) -> Result<Jwks, GatewayError> {
    JwksHttpClient::with_defaults()?.fetch(url).await
}

fn jwks_error(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::AuthTokenInvalid,
        message,
        true,
        Some("Verify the configured JWKS URL and authorization server response".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::JwksHttpClient;
    use crate::internal::domain::ErrorCode;
    use std::time::Duration as StdDuration;
    use url::Url;

    #[tokio::test]
    async fn oversized_chunked_jwks_is_rejected_without_waiting_for_body_end()
    -> Result<(), Box<dyn std::error::Error>> {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await?;
            stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n20\r\n01234567890123456789012345678901\r\n").await?;
            std::future::pending::<()>().await;
            Ok::<(), std::io::Error>(())
        });
        let response = reqwest::get(format!("http://{address}/jwks")).await?;
        let result = tokio::time::timeout(
            StdDuration::from_millis(500),
            super::read_bounded_jwks_body(response, 16),
        )
        .await;
        server.abort();
        let error = result?.err().ok_or("oversized stream accepted")?;
        assert!(error.message.contains("too large"));
        Ok(())
    }

    #[tokio::test]
    async fn discovery_client_blocks_cleartext_even_without_url_validation()
    -> Result<(), Box<dyn std::error::Error>> {
        let server = wiremock::MockServer::start().await;
        let client = JwksHttpClient::with_defaults()?;
        let error = client
            .http
            .get(server.uri())
            .send()
            .await
            .err()
            .ok_or("HTTP accepted")?;
        assert!(error.is_builder());
        assert!(
            server
                .received_requests()
                .await
                .ok_or("no capture")?
                .is_empty()
        );
        for url in [
            "https://user:pass@issuer.invalid/jwks",
            "https://issuer.invalid/jwks#fragment",
        ] {
            let error = client
                .fetch(&Url::parse(url)?)
                .await
                .err()
                .ok_or("unsafe URL accepted")?;
            assert!(error.message.contains("without credentials"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn rejects_non_https_jwks_url() {
        let Ok(client) = JwksHttpClient::new(StdDuration::from_secs(1), 1024) else {
            unreachable!("client should build");
        };
        let Ok(url) = Url::parse("http://issuer.example.com/jwks.json") else {
            unreachable!("static URL should parse");
        };
        let Err(error) = client.fetch(&url).await else {
            unreachable!("http scheme must be rejected without a network call");
        };
        assert_eq!(error.code, ErrorCode::AuthTokenInvalid);
    }

    #[tokio::test]
    async fn rejects_file_scheme_jwks_url() {
        let Ok(client) = JwksHttpClient::new(StdDuration::from_secs(1), 1024) else {
            unreachable!("client should build");
        };
        let Ok(url) = Url::parse("file:///etc/passwd") else {
            unreachable!("static URL should parse");
        };
        let Err(error) = client.fetch(&url).await else {
            unreachable!("file scheme must be rejected");
        };
        assert_eq!(error.code, ErrorCode::AuthTokenInvalid);
    }
}

#[cfg(test)]
mod discovery_boundaries {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    fn keys() -> Jwks {
        Jwks {
            keys: vec![Jwk {
                kid: Some("fixture-key".to_string()),
                kty: "RSA".to_string(),
                alg: Some("RS256".to_string()),
                k: None,
                n: Some("AQAB".to_string()),
                e: Some("AQAB".to_string()),
            }],
        }
    }
    #[tokio::test]
    async fn discovery_requires_a_successful_bounded_json_response() -> TestResult {
        let document = serde_json::to_vec(&keys())?;
        let client = JwksHttpClient::new(StdDuration::from_secs(1), document.len())?;
        let response = |status, body| {
            axum::http::Response::builder()
                .status(status)
                .body(body)
                .map(reqwest::Response::from)
        };
        assert_eq!(
            client
                .parse_response(response(200, document.clone())?)
                .await?,
            keys()
        );
        for status in [206, 301, 302, 307, 400, 503] {
            let result = client
                .parse_response(response(status, document.clone())?)
                .await;
            assert!(result.is_err(), "JWKS accepted from HTTP {status}");
        }
        for body in [b"invalid JSON".to_vec(), [document, vec![b' ']].concat()] {
            assert!(client.parse_response(response(200, body)?).await.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn bounded_response_reader_accepts_small_documents_and_refuses_declared_oversize()
    -> TestResult {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(keys()))
            .mount(&server)
            .await;
        let response = reqwest::get(format!("{}/keys", server.uri())).await?;
        let bytes = read_bounded_jwks_body(response, 4096).await?;
        assert_eq!(serde_json::from_slice::<Jwks>(&bytes)?, keys());
        let oversized = reqwest::get(format!("{}/keys", server.uri())).await?;
        assert!(read_bounded_jwks_body(oversized, 1).await.is_err());
        Ok(())
    }
    #[tokio::test]
    async fn truncated_discovery_body_is_a_safe_auth_failure() -> TestResult {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer).await?;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{}")
                .await?;
            Ok::<_, std::io::Error>(())
        });
        let response = reqwest::get(format!("http://{addr}/keys")).await?;
        let error = read_bounded_jwks_body(response, 4096)
            .await
            .err()
            .ok_or("truncated body accepted")?;
        assert_eq!(error.code, ErrorCode::AuthTokenInvalid);
        server.await??;
        Ok(())
    }
    #[tokio::test]
    async fn concurrent_unknown_key_ids_share_one_refresh_per_endpoint() -> TestResult {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let url = Url::parse("https://issuer.example/jwks")?;
        let now = OffsetDateTime::now_utc();
        let mut cache = JwksCache::default();
        cache.insert(&url, keys(), now);
        let cache = tokio::sync::Mutex::new(cache);
        let mut rotated = keys();
        rotated.keys[0].kid = Some("rotated".into());
        let requests = AtomicUsize::new(0);
        let lookup = async |kid: Option<&str>, when| {
            cache
                .lock()
                .await
                .cached_or_refresh(&url, when, kid, async {
                    requests.fetch_add(1, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    Ok(rotated.clone())
                })
                .await
        };
        let ready = now + MIN_KEY_REFRESH_INTERVAL;
        assert_eq!(lookup(Some("rotated"), now).await?, keys());
        assert_eq!(lookup(None, ready).await?, keys());
        assert_eq!(lookup(Some("fixture-key"), ready).await?, keys());
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        let (first, second, unrelated) = tokio::try_join!(
            lookup(Some("rotated"), ready),
            lookup(Some("rotated"), ready),
            lookup(Some("unrelated"), ready),
        )?;
        assert_eq!(first, rotated);
        assert_eq!(second, rotated);
        assert!(unrelated.select_key(Some("unrelated")).is_none());
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn failed_key_refresh_is_rate_limited_without_extending_expiration() -> TestResult {
        let url = Url::parse("https://issuer.example/jwks")?;
        let mut cache = JwksCache::default();
        let now = OffsetDateTime::now_utc();
        cache.insert(&url, keys(), now);
        let failure = || async { Err(jwks_error("test discovery failure")) };
        let attempt = now + DEFAULT_CACHE_TTL - Duration::SECOND;
        assert!(
            cache
                .cached_or_refresh(&url, attempt, Some("new"), failure())
                .await
                .is_err()
        );
        assert_eq!(
            cache
                .cached_or_refresh(&url, attempt, Some("another"), failure())
                .await?,
            keys()
        );
        assert!(
            cache
                .cached_or_refresh(
                    &url,
                    attempt + Duration::seconds(2),
                    Some("fixture-key"),
                    failure()
                )
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn cache_expiry_key_selection_and_failed_refresh_do_not_invent_keys() -> TestResult {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        drop(listener);
        let url = Url::parse(&format!("https://{address}/jwks"))?;
        let now = OffsetDateTime::now_utc();
        let mut cache = JwksCache::with_ttl(Duration::seconds(10));
        let jwks = keys();
        assert_eq!(
            jwks.select_key(Some("fixture-key"))
                .and_then(|key| key.kid.as_deref()),
            Some("fixture-key")
        );
        assert!(jwks.select_key(Some("missing")).is_none());
        assert!(jwks.select_key(None).is_some());
        let multiple = Jwks {
            keys: vec![jwks.keys[0].clone(), jwks.keys[0].clone()],
        };
        assert!(multiple.select_key(None).is_none());
        assert!(cache.get_cached(&url, now).is_none());
        cache.insert(&url, jwks.clone(), now);
        assert_eq!(
            cache
                .get_or_fetch(
                    &JwksHttpClient::with_defaults()?,
                    &url,
                    now + Duration::seconds(5)
                )
                .await?,
            jwks
        );
        assert!(
            cache
                .get_cached(&url, now + Duration::seconds(11))
                .is_none()
        );
        assert!(
            cache
                .get_or_fetch(
                    &JwksHttpClient::with_defaults()?,
                    &url,
                    now + Duration::seconds(11)
                )
                .await
                .is_err()
        );
        assert!(fetch_jwks(&url).await.is_err());
        Ok(())
    }
}
