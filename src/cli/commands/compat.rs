//! Bounded, read-only deployment diagnostics; never a provider attestation.
use crate::cli::output::print_output;
use crate::internal::domain::{ErrorCode, GatewayError};
use crate::internal::http_body::{BodyError, read_complete};
use reqwest::{
    Client, Response, StatusCode,
    header::{AUTHORIZATION, HeaderValue},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

const MAX_BODY: usize = 262_144;
const PROTOCOL: &str = "2025-11-25";

#[derive(Serialize)]
struct ProbeReport {
    evidence_kind: &'static str,
    provider_qualification: bool,
    probe_version: &'static str,
    gateway_version: String,
    observed_at: String,
    endpoint: Url,
    issuer: Url,
    request_id: uuid::Uuid,
    checks: [&'static str; 7],
    elapsed_ms: u128,
}

fn failure(message: &'static str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Check the deployment and use a dedicated ibkr:health:read-only OAuth token".into()),
    )
}

fn secure_url(input: &str) -> Result<Url, GatewayError> {
    Url::parse(input)
        .ok()
        .filter(crate::internal::config::validation::is_https_endpoint)
        .ok_or_else(|| failure("Probe URLs must be HTTPS without credentials, query or fragment"))
}

fn bearer(secret: &str) -> Result<HeaderValue, GatewayError> {
    if secret.is_empty()
        || secret.len() > 16_384
        || secret.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(failure(
            "Probe token must be nonempty, bounded and contain no whitespace",
        ));
    }
    let value = Zeroizing::new(format!("Bearer {secret}"));
    let mut header =
        HeaderValue::from_str(&value).map_err(|_| failure("Invalid probe token header"))?;
    header.set_sensitive(true);
    Ok(header)
}

fn corrupted_signature(token: &HeaderValue) -> Result<HeaderValue, GatewayError> {
    let jwt = token
        .to_str()
        .ok()
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| {
            value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
        .ok_or_else(|| failure("Probe requires a JWT bearer token"))?;
    let (unsigned, signature) = jwt
        .rsplit_once('.')
        .filter(|(unsigned, signature)| {
            unsigned.split('.').count() == 2
                && unsigned.split('.').all(|part| !part.is_empty())
                && !signature.is_empty()
        })
        .ok_or_else(|| failure("Probe requires a three-part JWT"))?;
    // Preserve valid claims and the known key id; alter a significant signature
    // byte so a malformed-token-only check cannot satisfy this denial test.
    let replacement = if signature.starts_with('A') { 'B' } else { 'A' };
    let invalid = Zeroizing::new(format!("{unsigned}.{replacement}{}", &signature[1..]));
    bearer(&invalid)
}

async fn body(response: Response) -> Result<Value, GatewayError> {
    let bytes = read_complete(response, MAX_BODY)
        .await
        .map_err(|error| match error {
            BodyError::Transport(_) => failure("Unable to read probe response"),
            BodyError::Partial => failure("Probe returned a partial response"),
            BodyError::TooLarge => failure("Probe response exceeded the size limit"),
        })?;
    serde_json::from_slice(&bytes).map_err(|_| failure("Probe response was not JSON"))
}

async fn exchange(
    client: &Client,
    endpoint: &Url,
    request_id: uuid::Uuid,
    token: Option<&HeaderValue>,
    payload: Value,
) -> Result<Response, GatewayError> {
    let mut request = client
        .post(endpoint.clone())
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL)
        .header("x-request-id", request_id.to_string())
        .json(&payload);
    if let Some(token) = token {
        request = request.header(AUTHORIZATION, token);
    }
    request
        .send()
        .await
        .map_err(|_| failure("MCP probe request failed"))
}

fn rpc(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

async fn result(response: Response, id: u64) -> Result<Value, GatewayError> {
    if response.status() != StatusCode::OK {
        return Err(failure("MCP probe expected HTTP 200"));
    }
    let value = body(response).await?;
    if value["jsonrpc"] != "2.0" || value["id"] != id || value.get("error").is_some() {
        return Err(failure("MCP probe received an invalid JSON-RPC result"));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| failure("MCP probe result was missing"))
}

fn probe_client() -> reqwest::ClientBuilder {
    Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .https_only(true)
}

async fn probe(
    client: Client,
    endpoint: Url,
    issuer: Url,
    token: HeaderValue,
) -> Result<ProbeReport, GatewayError> {
    let started = Instant::now();
    let request_id = uuid::Uuid::new_v4();
    let initialize = rpc(
        1,
        "initialize",
        json!({"protocolVersion":PROTOCOL,"capabilities":{},"clientInfo":{"name":"ibkr-deployment-probe","version":env!("CARGO_PKG_VERSION")}}),
    );
    // Derive discovery from the trusted endpoint, never from a remote Host or URL.
    let mut metadata_url = endpoint.clone();
    let suffix = if endpoint.path() == "/" {
        ""
    } else {
        endpoint.path()
    };
    metadata_url.set_path(&format!("/.well-known/oauth-protected-resource{suffix}"));
    let response = exchange(&client, &endpoint, request_id, None, initialize.clone()).await?;
    let challenge = format!("resource_metadata=\"{metadata_url}\"");
    if response.status() != StatusCode::UNAUTHORIZED
        || !response
            .headers()
            .get("www-authenticate")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("Bearer ") && value.contains(&challenge))
    {
        return Err(failure(
            "Missing-token probe expected an absolute OAuth metadata challenge and HTTP 401",
        ));
    }
    let metadata = client
        .get(metadata_url)
        .send()
        .await
        .map_err(|_| failure("Metadata probe failed"))?;
    if metadata.status() != StatusCode::OK {
        return Err(failure("Metadata probe expected HTTP 200"));
    }
    let metadata = body(metadata).await?;
    if metadata["resource"].as_str() != Some(endpoint.as_str())
        || metadata["authorization_servers"] != json!([issuer.as_str()])
    {
        return Err(failure(
            "OAuth metadata did not match the expected resource and issuer",
        ));
    }
    let invalid = corrupted_signature(&token)?;
    if exchange(
        &client,
        &endpoint,
        request_id,
        Some(&invalid),
        initialize.clone(),
    )
    .await?
    .status()
        != StatusCode::UNAUTHORIZED
    {
        return Err(failure("Invalid-token probe expected HTTP 401"));
    }
    let initialized = result(
        exchange(&client, &endpoint, request_id, Some(&token), initialize).await?,
        1,
    )
    .await?;
    if initialized["protocolVersion"] != PROTOCOL
        || !initialized["capabilities"]["tools"].is_object()
    {
        return Err(failure(
            "Probe initialize did not negotiate the expected tools protocol",
        ));
    }
    let gateway_version = initialized["serverInfo"]["version"]
        .as_str()
        .filter(|version| {
            !version.is_empty()
                && version.len() <= 64
                && version
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
        })
        .ok_or_else(|| failure("Probe server version was missing or invalid"))?
        .to_owned();
    if initialized["serverInfo"]["name"] != "ibkr-agent-gateway" {
        return Err(failure("Probe server identity was unexpected"));
    }
    if exchange(
        &client,
        &endpoint,
        request_id,
        Some(&token),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await?
    .status()
        != StatusCode::ACCEPTED
    {
        return Err(failure("Probe initialized notification expected HTTP 202"));
    }
    let tools = result(
        exchange(
            &client,
            &endpoint,
            request_id,
            Some(&token),
            rpc(2, "tools/list", json!({})),
        )
        .await?,
        2,
    )
    .await?;
    let tools = tools["tools"]
        .as_array()
        .filter(|tools| !tools.is_empty())
        .ok_or_else(|| failure("Probe tools list was empty or invalid"))?;
    if !tools.iter().any(|tool| tool["name"] == "ibkr_health")
        || tools
            .iter()
            .any(|tool| tool["annotations"]["scope"] != "ibkr:health:read")
    {
        return Err(failure(
            "Probe requires discovery limited to ibkr:health:read",
        ));
    }
    let health = result(
        exchange(
            &client,
            &endpoint,
            request_id,
            Some(&token),
            rpc(
                3,
                "tools/call",
                json!({"name":"ibkr_health","arguments":{}}),
            ),
        )
        .await?,
        3,
    )
    .await?;
    if health["isError"] != false
        || health["structuredContent"]["data"] != json!({"gateway":"ok","read_only":true})
    {
        return Err(failure("Probe health call returned an unexpected result"));
    }
    if exchange(
        &client,
        &endpoint,
        request_id,
        Some(&token),
        rpc(
            4,
            "tools/call",
            json!({"name":"ibkr_accounts_list","arguments":{}}),
        ),
    )
    .await?
    .status()
        != StatusCode::FORBIDDEN
    {
        return Err(failure("Probe account-scope denial expected HTTP 403"));
    }
    Ok(ProbeReport {
        evidence_kind: "direct_mcp_probe",
        provider_qualification: false,
        probe_version: env!("CARGO_PKG_VERSION"),
        gateway_version,
        observed_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| failure("Unable to timestamp probe"))?,
        endpoint,
        issuer,
        request_id,
        checks: [
            "missing_token_401",
            "trusted_metadata",
            "invalid_token_401",
            "initialize",
            "health_only_discovery",
            "health_call",
            "missing_scope_403",
        ],
        elapsed_ms: started.elapsed().as_millis(),
    })
}

/// Diagnoses a deployed OAuth MCP endpoint without invoking a model/provider API.
pub async fn run(
    endpoint: &str,
    issuer: &str,
    token_env: &str,
    json: bool,
) -> Result<(), GatewayError> {
    let endpoint = secure_url(endpoint)?;
    let issuer = secure_url(issuer)?;
    let secret = Zeroizing::new(
        std::env::var(token_env)
            .map_err(|_| failure("Probe token environment variable is unavailable"))?,
    );
    let token = bearer(&secret)?;
    let client = probe_client()
        .build()
        .map_err(|_| failure("Unable to build probe client"))?;
    let report = tokio::time::timeout(
        Duration::from_secs(30),
        probe(client, endpoint, issuer, token),
    )
    .await
    .map_err(|_| failure("MCP probe exceeded the overall deadline"))??;
    print_output(
        json,
        "MCP deployment probe passed; external provider qualification remains pending",
        &report,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    const SECRET: &str = "eyJhbGciOiJSUzI1NiJ9.eyJzY29wZSI6Imxia3I6aGVhbHRoOnJlYWQifQ.QUJDRA";

    #[derive(Clone)]
    struct Server {
        endpoint: String,
        fault: &'static str,
    }
    impl Respond for Server {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let invalid = json!({"sentinel":"never-echo-this-upstream-body-or-token"});
            if request.method == "GET" {
                if self.fault == "metadata_status" {
                    return ResponseTemplate::new(302)
                        .insert_header("location", "https://other.invalid/");
                }
                if self.fault == "metadata_body" {
                    return ResponseTemplate::new(200).set_body_string("not-json-private-body");
                }
                return ResponseTemplate::new(200).set_body_json(json!({"resource":if self.fault == "resource" { "https://foreign.invalid/mcp" } else { &self.endpoint },"authorization_servers":[if self.fault == "issuer" { "https://wrong.invalid/" } else { "https://issuer.invalid/" }]}));
            }
            let auth = request
                .headers
                .get(AUTHORIZATION)
                .and_then(|header| header.to_str().ok())
                .unwrap_or("");
            if auth.is_empty() {
                return ResponseTemplate::new(if self.fault == "missing_status" { 200 } else { 401 })
                    .insert_header("www-authenticate", if self.fault == "challenge" { "Bearer resource_metadata=\"https://foreign.invalid/metadata\"".to_owned() }
                        else { format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", self.endpoint.trim_end_matches("/mcp")) });
            }
            if auth != format!("Bearer {SECRET}") {
                return ResponseTemplate::new(
                    if self.fault == "invalid_token"
                        || (self.fault == "accept_forged_jwt" && auth.split('.').count() == 3)
                    {
                        200
                    } else {
                        401
                    },
                );
            }
            let payload: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            if payload["method"] == "notifications/initialized" {
                return ResponseTemplate::new(if self.fault == "notification" {
                    200
                } else {
                    202
                });
            }
            let id = payload["id"].as_u64().unwrap_or(0);
            if id == 4 {
                return ResponseTemplate::new(if self.fault == "scope" { 200 } else { 403 })
                    .set_body_json(invalid);
            }
            if self.fault == "rpc_status" {
                return ResponseTemplate::new(503).set_body_json(invalid);
            }
            if self.fault == "rpc_json" {
                return ResponseTemplate::new(200).set_body_string("secret-invalid-json");
            }
            if self.fault == "rpc_missing" {
                return ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":id}));
            }
            let result = match id {
                1 => {
                    json!({"protocolVersion":if self.fault == "protocol" { "invalid" } else { PROTOCOL },"capabilities":{"tools":{}},"serverInfo":{"name":if self.fault == "identity" {"other-service"} else {"ibkr-agent-gateway"},"version":if self.fault == "version" { "unsafe version" } else {"remote-test-version"}}})
                }
                2 if self.fault == "empty_tools" => json!({"tools":[]}),
                2 if self.fault == "tools" => {
                    json!({"tools":[{"name":"ibkr_health","annotations":{"scope":"ibkr:accounts:read"}}]})
                }
                2 => {
                    json!({"tools":[{"name":"ibkr_health","annotations":{"scope":"ibkr:health:read"}}]})
                }
                _ if self.fault == "health" => json!({"isError":true,"private":invalid}),
                _ => {
                    json!({"isError":false,"structuredContent":{"data":{"gateway":"ok","read_only":true}}})
                }
            };
            ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":if self.fault == "rpc_id" { 99 } else { id },"result":result}))
        }
    }

    async fn fixture(
        fault: &'static str,
    ) -> Result<(MockServer, Result<ProbeReport, GatewayError>), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        let endpoint = format!("{}/mcp", server.uri());
        Mock::given(any())
            .respond_with(Server {
                endpoint: endpoint.clone(),
                fault,
            })
            .mount(&server)
            .await;
        // Only the in-process wiremock fixture uses cleartext loopback.
        let result = probe(
            probe_client().https_only(false).build()?,
            Url::parse(&endpoint)?,
            Url::parse("https://issuer.invalid/")?,
            bearer(SECRET)?,
        )
        .await;
        Ok((server, result))
    }

    #[tokio::test]
    async fn bounded_probe_checks_protocol_auth_and_scopes_without_provider_claims() -> TestResult {
        let (server, report) = fixture("").await?;
        let report = serde_json::to_value(report?)?;
        assert_eq!(report["evidence_kind"], "direct_mcp_probe");
        assert_eq!(report["provider_qualification"], false);
        assert_eq!(report["gateway_version"], "remote-test-version");
        assert_eq!(report["probe_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(report["checks"].as_array().map(Vec::len), Some(7));
        assert!(!report.to_string().contains(SECRET));
        let requests = server.received_requests().await.ok_or("missing requests")?;
        assert_eq!(requests.len(), 8);
        assert!(
            requests[..2]
                .iter()
                .all(|request| !request.headers.contains_key(AUTHORIZATION))
        );
        assert!(
            requests
                .iter()
                .filter(|request| request.method == "POST")
                .all(|request| request.headers.contains_key("x-request-id"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn probe_refuses_a_server_accepting_forged_signatures_despite_rejecting_malformed_tokens()
    -> TestResult {
        let (_, report) = fixture("accept_forged_jwt").await?;
        assert!(
            report.is_err(),
            "malformed-token refusal alone does not prove signature verification"
        );
        Ok(())
    }

    #[tokio::test]
    async fn probe_fails_closed_at_each_remote_boundary_and_redacts_errors() -> TestResult {
        for fault in [
            "missing_status",
            "challenge",
            "metadata_status",
            "metadata_body",
            "resource",
            "issuer",
            "invalid_token",
            "rpc_status",
            "rpc_json",
            "rpc_missing",
            "rpc_id",
            "protocol",
            "identity",
            "version",
            "notification",
            "empty_tools",
            "tools",
            "health",
            "scope",
        ] {
            let (server, report) = fixture(fault).await?;
            let error = serde_json::to_value(report.err().ok_or(fault)?)?.to_string();
            assert!(!error.contains(SECRET), "{fault}");
            assert!(
                !error.contains("never-echo") && !error.contains("secret-invalid-json"),
                "{fault}"
            );
            let requests = server.received_requests().await.ok_or("missing requests")?;
            if [
                "missing_status",
                "challenge",
                "metadata_status",
                "metadata_body",
                "resource",
                "issuer",
            ]
            .contains(&fault)
            {
                assert!(
                    requests
                        .iter()
                        .all(|request| !request.headers.contains_key(AUTHORIZATION)),
                    "{fault}: credential sent before trusted discovery"
                );
            }
            if fault != "scope" {
                assert!(
                    !requests
                        .iter()
                        .any(|request| String::from_utf8_lossy(&request.body)
                            .contains("ibkr_accounts_list")),
                    "{fault}: unnecessary account call"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn urls_and_sensitive_headers_are_strictly_validated() -> TestResult {
        for url in [
            "not a URL",
            "http://localhost/mcp",
            "https://user:pass@example.com/mcp",
            "https://user@example.com/mcp",
            "https://example.com/mcp?secret=1",
            "https://example.com/mcp#fragment",
        ] {
            assert!(secure_url(url).is_err());
        }
        assert!(secure_url("https://example.com/mcp").is_ok());
        for token in [
            "",
            "line\r\ninjected",
            "with spaces",
            "tab\ttoken",
            "bad\0header",
        ] {
            assert!(bearer(token).is_err());
        }
        assert!(bearer(&"x".repeat(16_385)).is_err());
        assert!(bearer(SECRET)?.is_sensitive());
        for malformed in ["no.jwt", "a..b", "a.b.", "a.b.c?", "a.b.c.d"] {
            assert!(corrupted_signature(&bearer(malformed)?).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn response_limits_apply_with_and_without_content_length() -> TestResult {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; MAX_BODY + 1]))
            .mount(&server)
            .await;
        let client = probe_client().https_only(false).build()?;
        assert!(body(client.get(server.uri()).send().await?).await.is_err());
        let fragment = axum::http::Response::builder()
            .status(200)
            .header("content-range", "bytes 0-1/200")
            .body(b"{}".to_vec())?;
        assert!(body(fragment.into()).await.is_err());
        let oversized = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            MAX_BODY + 1,
            "x".repeat(MAX_BODY + 1)
        );
        let truncated =
            "HTTP/1.1 200 OK\r\nContent-Length: 128\r\nConnection: close\r\n\r\nprivate-value";
        for (frame, message) in [
            (oversized, "size limit"),
            (truncated.to_string(), "Unable to read"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            let task = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await?;
                assert_ne!(socket.read(&mut [0; 4096]).await?, 0);
                socket.write_all(frame.as_bytes()).await
            });
            let response = client.get(format!("http://{address}")).send().await?;
            let error = body(response)
                .await
                .err()
                .ok_or("invalid probe response accepted")?;
            task.await??;
            assert!(error.message.contains(message), "{}", error.message);
            assert!(!error.message.contains("private-value"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn probe_transport_rejects_cleartext_before_sending_a_request() -> TestResult {
        let server = MockServer::start().await;
        let error = probe_client()
            .build()?
            .get(server.uri())
            .send()
            .await
            .err()
            .ok_or("cleartext connection allowed")?;
        assert!(error.is_builder());
        assert!(
            server
                .received_requests()
                .await
                .ok_or("no capture")?
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn missing_environment_and_network_errors_remain_safe() -> TestResult {
        let absent = format!("R054_ABSENT_{}", uuid::Uuid::new_v4().simple());
        assert!(
            run(
                "https://example.invalid/mcp",
                "https://issuer.invalid/",
                &absent,
                true
            )
            .await
            .is_err()
        );
        let server = MockServer::start().await;
        let endpoint = format!("{}/mcp", server.uri());
        let error = run(&endpoint, "https://issuer.invalid/", &absent, true)
            .await
            .err()
            .ok_or("cleartext probe accepted")?;
        assert!(error.message.contains("Probe URLs must be HTTPS"));
        assert!(
            server
                .received_requests()
                .await
                .ok_or("no capture")?
                .is_empty()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = Url::parse(&format!("https://{}/mcp", listener.local_addr()?))?;
        drop(listener);
        assert!(
            probe(
                probe_client().build()?,
                endpoint,
                Url::parse("https://issuer.invalid/")?,
                bearer(SECRET)?
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
