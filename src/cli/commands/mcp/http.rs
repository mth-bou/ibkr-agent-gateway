//! HTTP listener, admission, authorization and JSON-RPC routing.

#[cfg(test)]
mod tests;
mod wire;

use super::{
    AuditResultStatus, ErrorCode, GatewayError, IbkrBackend, LiveOrderWriter, LiveTradingConfig,
    McpServeOptions, RemoteMcpConfig, SUPPORTED_PROTOCOL_VERSIONS, SqliteAuditWriter,
    StdioToolRuntime, handle_stdio_request, io_error, jsonrpc_error, output_error,
    record_mcp_tool_audit, run_periodic_maintenance, valid_jsonrpc_request,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Duration;
use wire::{read_http_request, write_http_response, write_http_response_with_timeout};

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy)]
struct HttpConnectionTimeouts {
    read: Duration,
    write: Duration,
}

impl Default for HttpConnectionTimeouts {
    fn default() -> Self {
        Self {
            read: Duration::from_secs(10),
            write: Duration::from_secs(10),
        }
    }
}

type HttpConnectionFuture<'a> = Pin<Box<dyn Future<Output = Result<(), GatewayError>> + 'a>>;

pub(super) async fn serve_http(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    live_config: &LiveTradingConfig,
    live_writer: &dyn LiveOrderWriter,
    options: &McpServeOptions<'_>,
    config: &RemoteMcpConfig,
) -> Result<(), GatewayError> {
    crate::internal::config::validate_remote_mcp_config(config, config.enabled)?;
    let Some(jwks_url) = config.jwks_url.clone() else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Remote MCP JWKS URL is not configured",
            false,
            Some("Configure remote_mcp.jwks_url".to_string()),
        ));
    };
    let listener = TcpListener::bind(&config.bind_address).await.map_err(|_| {
        GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            format!(
                "Unable to bind remote MCP HTTP listener on {}",
                config.bind_address
            ),
            true,
            Some("Choose an available remote_mcp bind address".to_string()),
        )
    })?;
    let jwks_client = crate::internal::oauth::JwksHttpClient::with_defaults()?;
    let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
    let rate_limiter = crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(config);
    let runtime = HttpServeRuntime {
        backend,
        audit_writer,
        live_config,
        live_writer,
        live_limit_policy: options.live_limit_policy,
        paper_writer: options.paper_writer,
        paper_trading_config: options.paper_trading_config,
        simulate_paper_groups: options.simulate_paper_groups,
        config,
        jwks_url,
        jwks_client,
        rate_limiter,
    };
    serve_http_listener(
        &runtime,
        &jwks_cache,
        listener,
        HttpConnectionTimeouts::default(),
    )
    .await
}

async fn serve_http_listener(
    runtime: &HttpServeRuntime<'_>,
    jwks_cache: &tokio::sync::Mutex<crate::internal::oauth::JwksCache>,
    listener: TcpListener,
    timeouts: HttpConnectionTimeouts,
) -> Result<(), GatewayError> {
    let mut connections: Vec<HttpConnectionFuture<'_>> = Vec::new();
    let maintenance = run_periodic_maintenance(
        runtime.backend,
        runtime.audit_writer,
        Duration::from_secs(runtime.live_config.reconciler_interval_seconds.max(1)),
    );
    tokio::pin!(maintenance);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (mut stream, _) = accepted.map_err(io_error)?;
                if http_connection_limit_reached(runtime.config, connections.len()) {
                    // A saturated or disconnected client cannot block admission indefinitely.
                    let _ = tokio::time::timeout(Duration::from_millis(100),
                        write_http_response(&mut stream, http_connection_limit_response(runtime.config))).await;
                } else {
                    connections.push(Box::pin(handle_http_connection(runtime, jwks_cache, stream, timeouts)));
                }
            }
            result = poll_one_http_connection(&mut connections), if !connections.is_empty() => {
                if let Err(error) = result {
                    tracing::warn!(error_code = ?error.code, "MCP HTTP connection ended with an error");
                }
            }
            _ = &mut maintenance => {}
        }
    }
}

struct HttpServeRuntime<'a> {
    backend: &'a dyn IbkrBackend,
    audit_writer: &'a SqliteAuditWriter,
    live_config: &'a LiveTradingConfig,
    live_writer: &'a dyn LiveOrderWriter,
    live_limit_policy: Option<&'a crate::internal::risk::LiveLimitPolicy>,
    paper_writer: &'a dyn crate::internal::orders::PaperOrderWriter,
    paper_trading_config: &'a crate::internal::config::PaperTradingConfig,
    simulate_paper_groups: bool,
    config: &'a RemoteMcpConfig,
    jwks_url: url::Url,
    jwks_client: crate::internal::oauth::JwksHttpClient,
    rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter,
}

#[cfg(test)]
async fn handle_http_request(
    runtime: &HttpServeRuntime<'_>,
    jwks_cache: &tokio::sync::Mutex<crate::internal::oauth::JwksCache>,
    request: ParsedHttpRequest,
) -> HttpResponse {
    handle_peer_request(runtime, jwks_cache, request, None).await
}

async fn handle_peer_request(
    runtime: &HttpServeRuntime<'_>,
    jwks_cache: &tokio::sync::Mutex<crate::internal::oauth::JwksCache>,
    request: ParsedHttpRequest,
    peer: Option<std::net::IpAddr>,
) -> HttpResponse {
    if !http_origin_allowed(runtime.config, &request.headers) {
        return http_json_response(
            403,
            json!({"error":"origin_forbidden", "message":"Origin is not allowed"}),
        );
    }
    if request.method == "GET"
        && crate::internal::mcp::oauth_metadata::is_protected_resource_metadata_path(
            runtime.config,
            &request.path,
        )
    {
        return http_transport_response(
            crate::internal::mcp::http_server::protected_resource_metadata_response(runtime.config),
        );
    }
    if request.path == crate::internal::mcp::http_server::MCP_HTTP_PATH && request.method != "POST"
    {
        let mut response = http_json_response(
            405,
            json!({"error":"method_not_allowed", "message":"This endpoint supports JSON POST requests; an SSE event stream is not provided"}),
        );
        response
            .headers
            .insert("allow".to_string(), "POST".to_string());
        return response;
    }
    if request.method != "POST" || request.path != crate::internal::mcp::http_server::MCP_HTTP_PATH
    {
        return http_json_response(
            404,
            json!({
                "error": "not_found",
                "message": "Use POST /mcp or GET /.well-known/oauth-protected-resource"
            }),
        );
    }
    if request
        .headers
        .get("mcp-protocol-version")
        .is_some_and(|version| !SUPPORTED_PROTOCOL_VERSIONS.contains(&version.as_str()))
    {
        return http_json_response(
            400,
            json!({"error":"unsupported_protocol_version", "supported":SUPPORTED_PROTOCOL_VERSIONS}),
        );
    }
    if !runtime.rate_limiter.allows_peer(peer) {
        return http_json_response(
            429,
            json!({
                "error": "rate_limited",
                "message": "Too many remote MCP authorization attempts"
            }),
        );
    }

    let body = match serde_json::from_slice::<Value>(&request.body) {
        Ok(body) => body,
        Err(_) => {
            return http_json_response(400, jsonrpc_error(Value::Null, -32700, "Parse error"));
        }
    };
    if !valid_jsonrpc_request(&body) {
        return http_json_response(400, jsonrpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let token = match crate::internal::mcp::http_auth::require_bearer_token(
        runtime.config,
        &request.headers,
    ) {
        Ok(token) => token,
        Err(response) => {
            if let Err(audit_error) = record_http_auth_audit(
                &Err(response.clone()),
                &request.headers,
                &body,
                runtime.audit_writer,
            )
            .await
            {
                return audit_error;
            }
            return http_transport_response(response);
        }
    };
    let kid = crate::internal::oauth::validator::refresh_key_id(token);
    let jwks = match jwks_cache
        .lock()
        .await
        .get_or_fetch_for_key(
            &runtime.jwks_client,
            &runtime.jwks_url,
            time::OffsetDateTime::now_utc(),
            kid.as_deref(),
        )
        .await
    {
        Ok(jwks) => jwks,
        Err(error) => {
            return http_json_response(
                503,
                json!({
                    "error": error.code,
                    "message": "Remote MCP cannot fetch JWKS"
                }),
            );
        }
    };
    let auth_verifier =
        match crate::internal::mcp::http_auth::RemoteMcpAuthVerifier::new(runtime.config, &jwks) {
            Ok(auth_verifier) => auth_verifier,
            Err(error) => {
                return http_json_response(
                    503,
                    json!({
                        "error": error.code,
                        "message": "Remote MCP cannot prepare token validation"
                    }),
                );
            }
        };
    let auth_context = match authorize_http_jsonrpc(
        runtime.config,
        &auth_verifier,
        &request.headers,
        &body,
        runtime.audit_writer,
    )
    .await
    {
        Ok(context) => context,
        Err(response) => return response,
    };
    if !runtime
        .rate_limiter
        .allows_user(auth_context.user_id.as_str())
    {
        return http_json_response(
            429,
            json!({"error":"rate_limited","message":"Too many authenticated requests"}),
        );
    }
    let tool_runtime = StdioToolRuntime {
        backend: runtime.backend,
        audit_writer: runtime.audit_writer,
        scopes: &auth_context.scopes,
        user_id: auth_context.user_id.clone(),
        request_id: Some(auth_context.request_id.clone()),
        session_id: auth_context.session_id.clone(),
        live_config: runtime.live_config,
        live_writer: runtime.live_writer,
        live_limit_policy: runtime.live_limit_policy,
        paper_writer: runtime.paper_writer,
        paper_trading_config: runtime.paper_trading_config,
        simulate_paper_groups: runtime.simulate_paper_groups,
        enable_paper_simulation: false,
    };
    match handle_stdio_request(&tool_runtime, &body).await {
        Some(response) => http_json_response(200, response),
        None => HttpResponse {
            status: 202,
            headers: BTreeMap::new(),
            body: Vec::new(),
        },
    }
}

async fn handle_http_connection(
    runtime: &HttpServeRuntime<'_>,
    jwks_cache: &tokio::sync::Mutex<crate::internal::oauth::JwksCache>,
    mut stream: TcpStream,
    timeouts: HttpConnectionTimeouts,
) -> Result<(), GatewayError> {
    let response = match tokio::time::timeout(timeouts.read, read_http_request(&mut stream)).await {
        Ok(Ok(request)) => {
            handle_peer_request(
                runtime,
                jwks_cache,
                request,
                stream.peer_addr().ok().map(|addr| addr.ip()),
            )
            .await
        }
        Err(_) => http_json_response(
            408,
            json!({"error":"request_timeout", "message":"HTTP request deadline expired"}),
        ),
        Ok(Err(error)) => http_json_response(
            400,
            json!({
                "error": error.code,
                "message": error.message
            }),
        ),
    };
    write_http_response_with_timeout(&mut stream, response, timeouts.write).await
}

fn http_connection_limit_reached(config: &RemoteMcpConfig, active_connections: usize) -> bool {
    active_connections >= config.max_connections
}

fn http_connection_limit_response(config: &RemoteMcpConfig) -> HttpResponse {
    http_json_response(
        503,
        json!({
            "error": "connection_limit_reached",
            "message": "Too many concurrent remote MCP HTTP connections",
            "max_connections": config.max_connections
        }),
    )
}

async fn poll_one_http_connection(
    connections: &mut Vec<HttpConnectionFuture<'_>>,
) -> Result<(), GatewayError> {
    std::future::poll_fn(|cx| {
        let mut index = 0;
        while index < connections.len() {
            match connections[index].as_mut().poll(cx) {
                Poll::Ready(result) => {
                    drop(connections.swap_remove(index));
                    return Poll::Ready(result);
                }
                Poll::Pending => index += 1,
            }
        }
        Poll::Pending
    })
    .await
}

async fn record_http_auth_audit(
    auth: &Result<
        crate::internal::auth::RemoteAuthContext,
        crate::internal::mcp::http_server::HttpMcpResponse,
    >,
    headers: &BTreeMap<String, String>,
    body: &Value,
    audit_writer: &SqliteAuditWriter,
) -> Result<(), HttpResponse> {
    let status = if auth.is_ok() {
        AuditResultStatus::Authenticated
    } else {
        AuditResultStatus::DeniedAuth
    };
    let ids = crate::internal::mcp::session::HttpMcpSessionIds::from_headers(headers);
    let mut event = crate::internal::oauth::audit::build_remote_auth_audit_event(
        auth.as_ref()
            .map_or("unauthenticated", |context| context.subject.as_str()),
        auth.as_ref().map_or("", |context| context.issuer.as_str()),
        Vec::new(),
        status,
        None,
        None,
    );
    event.request_id = ids.request_id;
    event.session_id = ids.session_id;
    let safe_body = crate::internal::audit::redaction::scrub_json(body.clone()).0;
    event.input_hash = Some(crate::internal::audit::sha256_hex(
        &serde_json::to_vec(&safe_body)
            .map_err(output_error)
            .map_err(audit_unavailable_http_response)?,
    ));
    if let Ok(context) = auth {
        event.user_id = context.user_id.clone();
        event.request_id = context.request_id.clone();
        event.session_id = context.session_id.clone();
        event.scopes = context.scopes.as_set().iter().cloned().collect();
    } else if let Err(response) = auth {
        event.error_code = serde_json::from_value(response.body["error"].clone()).ok();
    }
    event.output_hash = Some(crate::internal::audit::sha256_hex(
        &serde_json::to_vec(
            &json!({"status":status, "user_id":event.user_id, "error_code":event.error_code}),
        )
        .map_err(output_error)
        .map_err(audit_unavailable_http_response)?,
    ));
    audit_writer
        .append(&event)
        .await
        .map_err(audit_unavailable_http_response)?;
    Ok(())
}

async fn authorize_http_jsonrpc(
    config: &RemoteMcpConfig,
    auth_verifier: &crate::internal::mcp::http_auth::RemoteMcpAuthVerifier,
    headers: &BTreeMap<String, String>,
    body: &Value,
    audit_writer: &SqliteAuditWriter,
) -> Result<crate::internal::auth::RemoteAuthContext, HttpResponse> {
    let auth = crate::internal::mcp::http_auth::authorize_remote_request_without_required_scope(
        config,
        auth_verifier,
        headers,
    );
    record_http_auth_audit(&auth, headers, body, audit_writer).await?;
    let context = auth.map_err(http_transport_response)?;
    if body.get("method").and_then(Value::as_str) == Some("tools/call") {
        let tool_name = body["params"]["name"]
            .as_str()
            .unwrap_or("<missing-tool-name>");
        let args = body["params"].get("arguments").unwrap_or(&Value::Null);
        if let Some(tool) = crate::internal::mcp::registry::find_local_tool_schema(tool_name)
            && let Some(missing) = std::iter::once(tool.scope.as_str())
                .chain(crate::internal::mcp::insights::extra_scope(tool_name, args))
                .find(|scope| !context.scopes.contains(scope))
        {
            let audit_context = crate::internal::mcp::audit::McpAuditContext {
                user_id: context.user_id.clone(),
                request_id: context.request_id.clone(),
                session_id: context.session_id.clone(),
                account_id_hash: args
                    .get("account_id")
                    .and_then(Value::as_str)
                    .map(|account| audit_writer.compute_account_id_hash(account))
                    .transpose()
                    .map_err(audit_unavailable_http_response)?,
                input_hash: crate::internal::audit::sha256_hex(
                    &serde_json::to_vec(
                        &crate::internal::audit::redaction::scrub_json(args.clone()).0,
                    )
                    .map_err(output_error)
                    .map_err(audit_unavailable_http_response)?,
                ),
            };
            record_mcp_tool_audit(audit_writer, &audit_context, tool_name, missing, None)
                .await
                .map_err(audit_unavailable_http_response)?;
            let error = GatewayError::new(
                ErrorCode::AuthMissingScope,
                "Missing required tool scope",
                false,
                None,
            );
            record_mcp_tool_audit(
                audit_writer,
                &audit_context,
                tool_name,
                missing,
                Some(&Err(error)),
            )
            .await
            .map_err(audit_unavailable_http_response)?;
            return Err(http_json_response(
                403,
                json!({"error":ErrorCode::AuthMissingScope, "message":"Authorization failed",
                    "oauth_protected_resource":crate::internal::mcp::oauth_metadata::protected_resource_metadata(config)}),
            ));
        }
    }
    Ok(context)
}

fn audit_unavailable_http_response(_error: GatewayError) -> HttpResponse {
    http_json_response(
        503,
        json!({"error":ErrorCode::AuditWriteFailed, "message":"MCP audit is unavailable"}),
    )
}

fn http_origin_allowed(config: &RemoteMcpConfig, headers: &BTreeMap<String, String>) -> bool {
    let Some(origin) = headers.get("origin") else {
        return true;
    };
    let Ok(origin) = url::Url::parse(origin) else {
        return false;
    };
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return false;
    }
    if config
        .resource
        .as_ref()
        .is_some_and(|resource| origin.origin() == resource.origin())
    {
        return true;
    }
    let Ok(bind) = config.bind_address.parse::<std::net::SocketAddr>() else {
        return false;
    };
    let local_host = origin.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    local_host && origin.port_or_known_default() == Some(bind.port())
}

#[derive(Debug)]
struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn http_transport_response(
    response: crate::internal::mcp::http_server::HttpMcpResponse,
) -> HttpResponse {
    let body = serde_json::to_vec(&response.body).unwrap_or_else(|_| b"{}".to_vec());
    HttpResponse {
        status: response.status,
        headers: response.headers,
        body,
    }
}

fn http_json_response(status: u16, body: Value) -> HttpResponse {
    let body = crate::internal::audit::redaction::scrub_json(body).0;
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), "application/json".to_string());
    HttpResponse {
        status,
        headers,
        body: serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec()),
    }
}
