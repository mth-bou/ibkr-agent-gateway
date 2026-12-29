//! MCP serve command.

use super::{account::parse_account_id, market::parse_contract_id};
use crate::cli::output::print_output;
use crate::internal::audit::{AuditResultStatus, AuditTailRequest, SqliteAuditWriter};
use crate::internal::auth::ScopeSet;
use crate::internal::backend::IbkrBackend;
use crate::internal::config::{LiveTradingConfig, RemoteMcpConfig};
use crate::internal::domain::{
    ErrorCode, GatewayError, HistoricalBarsRequest, LocalUserId, OrdersHistoryRequest,
    ReadOnlyOrderStatus, RequestId, SessionId,
};
use crate::internal::mcp::{
    capabilities::Capabilities, registry, tools::orders_paper::PAPER_ORDER_SIMULATE_TOOL,
};
use crate::internal::orders::LiveOrderWriter;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::task::Poll;
use time::OffsetDateTime;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Duration, MissedTickBehavior};

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;
const MAX_STDIO_FRAME_BYTES: usize = 1024 * 1024;
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";
/// Both transports refresh the existing broker session every minute; authentication remains manual.
const BROKER_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);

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

/// MCP serve output.
#[derive(Debug, Serialize)]
pub struct McpServeOutput {
    /// Transport name.
    pub transport: String,
    /// Status message.
    pub status: String,
    /// Number of tools visible with all configured scopes.
    pub tool_count: usize,
    /// Tool names in the same order as tools/list.
    pub tools: Vec<String>,
}

/// MCP serve command options.
pub struct McpServeOptions<'a> {
    /// Transport.
    pub transport: &'a str,
    /// Print a transport description and exit.
    pub describe: bool,
    /// Whether remote HTTP MCP is explicitly enabled for this invocation.
    pub enable_remote_mcp: bool,
    /// HTTP bind address.
    pub bind: &'a str,
    /// Remote MCP config loaded from the runtime config file.
    pub remote_mcp_config: &'a RemoteMcpConfig,
    /// Emit JSON output.
    pub json: bool,
    /// Live lifecycle reconciliation interval in seconds.
    pub live_reconciler_interval_seconds: u64,
    /// Deprecated startup override, refused outside describe-only mode.
    pub open_live_kill_switch: bool,
    /// Explicit live policy loaded from operator configuration.
    pub live_limit_policy: Option<&'a crate::internal::risk::LiveLimitPolicy>,
    /// Explicitly selected paper broker writer.
    pub paper_writer: &'a dyn crate::internal::orders::PaperOrderWriter,
    /// Validated operator-owned paper account allowlist.
    pub paper_trading_config: &'a crate::internal::config::PaperTradingConfig,
    /// Whether grouped paper calls are explicitly offline simulations.
    pub simulate_paper_groups: bool,
    /// Validated local demo capability, separate from the paper writer.
    pub enable_paper_simulation: bool,
}

/// Runs `ibkr-agent mcp serve`.
pub async fn serve(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    scopes: &ScopeSet,
    live_config: &LiveTradingConfig,
    live_writer: &dyn LiveOrderWriter,
    options: McpServeOptions<'_>,
) -> Result<(), GatewayError> {
    if options.open_live_kill_switch && !options.describe {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "MCP startup cannot change the live kill switch",
            false,
            Some("Use the authorized kill-switch open command with a reason".to_string()),
        ));
    }
    let capabilities = Capabilities::new(
        backend.kind(),
        live_config,
        options.live_limit_policy,
        options.paper_trading_config,
        options.simulate_paper_groups,
        options.enable_paper_simulation,
    );
    let summary = match options.transport {
        "stdio" => {
            if options.describe {
                crate::internal::mcp::server::stdio_summary(scopes, capabilities)
            } else {
                crate::cli::runtime::recover_orders(audit_writer, backend).await?;
                return serve_stdio(
                    backend,
                    audit_writer,
                    scopes,
                    live_config,
                    live_writer,
                    &options,
                )
                .await;
            }
        }
        "http" => {
            if !options.enable_remote_mcp {
                return Err(GatewayError::new(
                    ErrorCode::ConfigRemoteMcpForbidden,
                    "HTTP MCP requires explicit remote enablement",
                    false,
                    Some("Pass --enable-remote-mcp with complete OAuth configuration".to_string()),
                ));
            }
            if !options.remote_mcp_config.enabled {
                return Err(GatewayError::new(
                    ErrorCode::ConfigRemoteMcpForbidden,
                    "HTTP MCP requires remote_mcp.enabled in the runtime config",
                    false,
                    Some("Configure remote_mcp before passing --enable-remote-mcp".to_string()),
                ));
            }
            let mut config = options.remote_mcp_config.clone();
            config.bind_address = options.bind.to_string();
            if options.describe {
                crate::internal::mcp::server::http_summary(&config, capabilities)?
            } else {
                crate::cli::runtime::recover_orders(audit_writer, backend).await?;
                return serve_http(
                    backend,
                    audit_writer,
                    live_config,
                    live_writer,
                    &options,
                    &config,
                )
                .await;
            }
        }
        _ => {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Unsupported MCP transport",
                false,
                Some("Use --transport stdio or --transport http".to_string()),
            ));
        }
    };
    let output = McpServeOutput {
        transport: options.transport.to_string(),
        status: summary.status,
        tool_count: summary.tools.len(),
        tools: summary.tools,
    };
    print_output(options.json, &output.status, &output)
}

async fn serve_http(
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
    if let Err(response) =
        crate::internal::mcp::http_auth::require_bearer_token(runtime.config, &request.headers)
    {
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
    let jwks = match jwks_cache
        .lock()
        .await
        .get_or_fetch(
            &runtime.jwks_client,
            &runtime.jwks_url,
            time::OffsetDateTime::now_utc(),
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
        if let Some(tool) = crate::internal::mcp::registry::find_local_tool_schema(tool_name)
            && !context.scopes.contains(&tool.scope)
        {
            let args = body["params"].get("arguments").unwrap_or(&Value::Null);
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
            record_mcp_tool_audit(audit_writer, &audit_context, tool_name, &tool.scope, None)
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
                &tool.scope,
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

fn valid_jsonrpc_request(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    let Some(method) = object
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
    else {
        return false;
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object
            .get("params")
            .is_some_and(|params| !params.is_object())
        || object.contains_key("result")
        || object.contains_key("error")
    {
        return false;
    }
    match object.get("id") {
        Some(id) => {
            !method.starts_with("notifications/") && (id.is_string() || id.is_i64() || id.is_u64())
        }
        None => method.starts_with("notifications/"),
    }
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

async fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest, GatewayError> {
    let mut buffer = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 1024];
        let read = stream.read(&mut chunk).await.map_err(io_error)?;
        if read == 0 {
            return Err(invalid_http_request("HTTP request ended before headers"));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_HTTP_HEADER_BYTES + MAX_HTTP_BODY_BYTES {
            return Err(invalid_http_request("HTTP request is too large"));
        }
        if let Some(index) = find_header_end(&buffer) {
            if index + 4 > MAX_HTTP_HEADER_BYTES {
                return Err(invalid_http_request("HTTP request headers are too large"));
            }
            break index;
        }
        if buffer.len() > MAX_HTTP_HEADER_BYTES {
            return Err(invalid_http_request("HTTP request headers are too large"));
        }
    };
    let header_bytes = &buffer[..header_end];
    let header_text = std::str::from_utf8(header_bytes)
        .map_err(|_| invalid_http_request("HTTP request headers are not UTF-8"))?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .filter(|line| !line.trim().is_empty())
        .ok_or_else(|| invalid_http_request("HTTP request line is missing"))?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts
        .next()
        .ok_or_else(|| invalid_http_request("HTTP method is missing"))?
        .to_string();
    let path = request_parts
        .next()
        .ok_or_else(|| invalid_http_request("HTTP path is missing"))?
        .split('?')
        .next()
        .unwrap_or_default()
        .to_string();
    if !path.starts_with('/')
        || !matches!(request_parts.next(), Some("HTTP/1.1" | "HTTP/1.0"))
        || request_parts.next().is_some()
    {
        return Err(invalid_http_request("HTTP request line is invalid"));
    }
    let mut headers = BTreeMap::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(invalid_http_request("HTTP header is malformed"));
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || value
                .bytes()
                .any(|byte| byte.is_ascii_control() && byte != b'\t')
        {
            return Err(invalid_http_request("HTTP header is invalid"));
        }
        if headers
            .insert(name.to_ascii_lowercase(), value.trim().to_string())
            .is_some()
        {
            return Err(invalid_http_request(
                "Duplicate HTTP headers are not supported",
            ));
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(invalid_http_request(
            "HTTP transfer-encoding is not supported",
        ));
    }
    if headers
        .get("content-length")
        .is_some_and(|value| value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(invalid_http_request("HTTP content-length is invalid"));
    }
    let content_length = headers
        .get("content-length")
        .map(|value| usize::from_str(value))
        .transpose()
        .map_err(|_| invalid_http_request("HTTP content-length is invalid"))?
        .unwrap_or(0);
    if content_length > MAX_HTTP_BODY_BYTES {
        return Err(invalid_http_request("HTTP request body is too large"));
    }

    let body_start = header_end + 4;
    let mut body = buffer.get(body_start..).unwrap_or_default().to_vec();
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let mut chunk = vec![0_u8; remaining.min(8192)];
        let read = stream.read(&mut chunk).await.map_err(io_error)?;
        if read == 0 {
            return Err(invalid_http_request("HTTP request body ended early"));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);

    Ok(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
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

async fn write_http_response_with_timeout(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    response: HttpResponse,
    duration: Duration,
) -> Result<(), GatewayError> {
    tokio::time::timeout(duration, write_http_response(stream, response))
        .await
        .map_err(|_| io_error(std::io::Error::from(std::io::ErrorKind::TimedOut)))?
}

async fn write_http_response(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    mut response: HttpResponse,
) -> Result<(), GatewayError> {
    response.headers.insert(
        "content-length".to_string(),
        response.body.len().to_string(),
    );
    response
        .headers
        .insert("connection".to_string(), "close".to_string());
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        http_reason(response.status)
    );
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.map_err(io_error)?;
    stream.write_all(&response.body).await.map_err(io_error)?;
    stream.flush().await.map_err(io_error)
}

const fn http_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn maintenance_interval(period: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval.reset();
    interval
}

async fn run_periodic_maintenance(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    reconciliation_period: Duration,
) {
    let reconcile = async {
        let mut interval = maintenance_interval(reconciliation_period);
        loop {
            interval.tick().await;
            if let Err(error) = run_reconciliation_tick(backend, audit_writer).await {
                tracing::warn!(error_code = ?error.code, "MCP live reconciliation tick failed");
            }
        }
    };
    let keepalive = async {
        let mut interval = maintenance_interval(BROKER_KEEPALIVE_INTERVAL);
        loop {
            interval.tick().await;
            if let Err(error) = run_keepalive_tick(backend, audit_writer).await {
                tracing::warn!(error_code = ?error.code, "MCP broker keepalive tick failed");
            }
        }
    };
    tokio::join!(reconcile, keepalive);
}

async fn run_reconciliation_tick(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
) -> Result<crate::internal::orders::LiveOrderReconciliationReport, GatewayError> {
    crate::internal::orders::reconcile_live_orders_once(audit_writer, backend).await
}

async fn run_keepalive_tick(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
) -> Result<crate::internal::domain::BrokerSessionStatus, GatewayError> {
    let mut event = crate::internal::mcp::build_mcp_tool_event(
        "ibkr_session_keepalive",
        crate::internal::auth::HEALTH_READ,
        AuditResultStatus::Called,
    );
    event.user_id = LocalUserId::from_static("mcp-maintenance");
    audit_writer.append(&event).await?;
    let result = crate::internal::mcp::keepalive_once(backend).await;
    event.event_id = crate::internal::domain::AuditEventId::new();
    event.timestamp = OffsetDateTime::now_utc();
    event.event_type = crate::internal::audit::AuditEventType::BackendSessionChecked;
    event.result_status = if result.is_ok() {
        AuditResultStatus::Completed
    } else {
        AuditResultStatus::Failed
    };
    if let Err(error) = &result {
        event.error_code = Some(error.code);
    }
    audit_writer.append(&event).await?;
    result
}

async fn read_bounded_stdio_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>, GatewayError> {
    // read_until retains bytes already appended to buffer when select cancels this future.
    // Limit each continuation using the retained length so missing newlines cannot grow memory.
    let remaining = MAX_STDIO_FRAME_BYTES
        .saturating_add(1)
        .saturating_sub(buffer.len());
    let read = (&mut *reader)
        .take(remaining as u64)
        .read_until(b'\n', buffer)
        .await
        .map_err(io_error)?;
    if buffer.len() > MAX_STDIO_FRAME_BYTES {
        return Err(invalid_mcp_request(
            "MCP stdio frame exceeds the maximum size",
        ));
    }
    if read == 0 && buffer.is_empty() {
        return Ok(None);
    }
    Ok(Some(std::mem::take(buffer)))
}

async fn serve_stdio(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    scopes: &ScopeSet,
    live_config: &LiveTradingConfig,
    live_writer: &dyn LiveOrderWriter,
    options: &McpServeOptions<'_>,
) -> Result<(), GatewayError> {
    let runtime = StdioToolRuntime {
        backend,
        audit_writer,
        scopes,
        user_id: LocalUserId::from_static("local-user"),
        request_id: None,
        session_id: SessionId::new(),
        live_config,
        live_writer,
        live_limit_policy: options.live_limit_policy,
        paper_writer: options.paper_writer,
        paper_trading_config: options.paper_trading_config,
        simulate_paper_groups: options.simulate_paper_groups,
        enable_paper_simulation: options.enable_paper_simulation,
    };
    let maintenance = run_periodic_maintenance(
        backend,
        audit_writer,
        Duration::from_secs(options.live_reconciler_interval_seconds.max(1)),
    );
    drive_stdio(
        &runtime,
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        maintenance,
    )
    .await
}

async fn drive_stdio(
    runtime: &StdioToolRuntime<'_>,
    mut reader: impl tokio::io::AsyncBufRead + Unpin,
    mut stdout: impl tokio::io::AsyncWrite + Unpin,
    maintenance: impl Future<Output = ()>,
) -> Result<(), GatewayError> {
    let requests = async {
        let mut frame_buffer = Vec::new();
        while let Some(frame) = read_bounded_stdio_frame(&mut reader, &mut frame_buffer).await? {
            if frame.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let response = match serde_json::from_slice::<Value>(&frame) {
                Ok(request) => handle_stdio_request(runtime, &request).await,
                Err(_) => Some(jsonrpc_error(Value::Null, -32700, "Parse error")),
            };
            let Some(response) = response else {
                continue;
            };
            let rendered = serde_json::to_string(&response).map_err(|_| {
                GatewayError::new(
                    ErrorCode::OutputUnsafe,
                    "Failed to serialize MCP response",
                    false,
                    Some("Retry the MCP request".to_string()),
                )
            })?;
            stdout
                .write_all(rendered.as_bytes())
                .await
                .map_err(io_error)?;
            stdout.write_all(b"\n").await.map_err(io_error)?;
            stdout.flush().await.map_err(io_error)?;
        }
        Ok(())
    };
    // Maintenance can hold the only SQLite connection. Keep polling it throughout
    // request handling and output, including while a tool waits to append its audit.
    tokio::pin!(requests);
    tokio::select! {
        result = &mut requests => result,
        () = maintenance => requests.await,
    }
}

#[derive(Clone)]
struct StdioToolRuntime<'a> {
    backend: &'a dyn IbkrBackend,
    audit_writer: &'a SqliteAuditWriter,
    scopes: &'a ScopeSet,
    user_id: LocalUserId,
    request_id: Option<RequestId>,
    session_id: SessionId,
    live_config: &'a LiveTradingConfig,
    live_writer: &'a dyn LiveOrderWriter,
    live_limit_policy: Option<&'a crate::internal::risk::LiveLimitPolicy>,
    paper_writer: &'a dyn crate::internal::orders::PaperOrderWriter,
    paper_trading_config: &'a crate::internal::config::PaperTradingConfig,
    simulate_paper_groups: bool,
    enable_paper_simulation: bool,
}

impl StdioToolRuntime<'_> {
    fn capabilities(&self) -> Capabilities {
        Capabilities::new(
            self.backend.kind(),
            self.live_config,
            self.live_limit_policy,
            self.paper_trading_config,
            self.simulate_paper_groups,
            self.enable_paper_simulation,
        )
    }
    fn find_tool(&self, name: &str) -> Option<crate::internal::mcp::ToolSchema> {
        if name == PAPER_ORDER_SIMULATE_TOOL {
            registry::paper_simulation_schema(self.scopes, self.enable_paper_simulation)
        } else {
            registry::find_local_tool_schema(name)
        }
    }
}

async fn handle_stdio_request(runtime: &StdioToolRuntime<'_>, request: &Value) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if !valid_jsonrpc_request(request) {
        return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(id, -32600, "Invalid Request"));
    };

    match method {
        "initialize" => {
            let Some(requested) = request["params"]["protocolVersion"].as_str() else {
                return Some(jsonrpc_error(
                    id,
                    -32602,
                    "initialize requires params.protocolVersion",
                ));
            };
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            Some(jsonrpc_result(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "serverInfo":{"name":"ibkr-agent-gateway", "version":env!("CARGO_PKG_VERSION")},
                    "capabilities":{"tools":{}}
                }),
            ))
        }
        "ping" => Some(jsonrpc_result(id, json!({}))),
        "notifications/initialized" => None,
        "tools/list" => Some(jsonrpc_result(
            id,
            json!({
                "tools": registry::transport_tool_schemas(runtime.scopes, runtime.capabilities())
                    .into_iter()
                    .map(crate::internal::mcp::ToolSchema::discovery_entry)
                    .collect::<Vec<_>>()
            }),
        )),
        "tools/call" => Some(match call_tool(runtime, request).await {
            Ok(value) => {
                let safe_value = crate::internal::audit::redaction::scrub_json(value).0;
                jsonrpc_result(
                    id,
                    json!({
                        "content":[{"type":"text", "text":safe_value.to_string()}],
                        "structuredContent":{"data":safe_value},
                        "isError":false
                    }),
                )
            }
            Err(failure) => tool_failure_response(id, failure),
        }),
        _ => Some(jsonrpc_error(id, -32601, "Method not found")),
    }
}

#[derive(Debug, thiserror::Error)]
enum ToolFailure {
    #[error(transparent)]
    Gateway(#[from] GatewayError),
    #[error(transparent)]
    InvalidParams(GatewayError),
}

fn tool_failure_response(id: Value, failure: ToolFailure) -> Value {
    use crate::internal::audit::redaction::{contains_secret_material, scrub_text};

    let error = match failure {
        ToolFailure::InvalidParams(error) => {
            return jsonrpc_error(id, -32602, &scrub_text(&error.to_string()));
        }
        ToolFailure::Gateway(error) => error,
    };
    let mut message = scrub_text(&error.to_string());
    match error.code {
        ErrorCode::AuditWriteFailed | ErrorCode::AuditChainInvalid | ErrorCode::OutputUnsafe => {
            return jsonrpc_error(id, -32603, &message);
        }
        ErrorCode::AuthMissingScope | ErrorCode::AuditReadForbidden => {
            return jsonrpc_error(id, -32000, &message);
        }
        _ => {}
    }
    // Preserve the text fallback for clients that do not display MCP metadata.
    let action = error
        .user_action
        .as_deref()
        .filter(|text| !contains_secret_material(text));
    if let Some(action) = action {
        message.push('\n');
        message.push_str(action);
    }
    message.push_str(if error.retryable {
        "\nThis failure may be temporary."
    } else {
        "\nDo not retry the same request unchanged."
    });
    jsonrpc_result(
        id,
        json!({
            "isError": true,
            "content": [{"type":"text", "text":message}],
            "_meta": {"code":error.code, "retryable":error.retryable, "user_action":action},
        }),
    )
}

async fn call_tool(runtime: &StdioToolRuntime<'_>, request: &Value) -> Result<Value, ToolFailure> {
    let params = request.get("params").unwrap_or(&Value::Null);
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("<missing-tool-name>");
    let empty_arguments = json!({});
    let args = params.get("arguments").unwrap_or(&empty_arguments);
    let tool = runtime.find_tool(name);
    let scope = tool.as_ref().map_or("", |tool| tool.scope.as_str());
    let context = mcp_audit_context(runtime, args)?;
    // Fail closed before reads, workflow persistence, or broker writes.
    record_mcp_tool_audit(runtime.audit_writer, &context, name, scope, None).await?;
    let validation = tool
        .as_ref()
        .ok_or_else(|| unavailable_mcp_tool(name))
        .and_then(|_| crate::internal::mcp::enforce_scope(runtime.scopes, scope))
        .and_then(|()| registry::validate_tool_arguments(name, args));
    let invalid_params = validation.as_ref().is_err_and(|error| {
        matches!(
            error.code,
            ErrorCode::ConfigInvalid | ErrorCode::ReadonlyWriteForbidden
        )
    });
    let result = match validation {
        Ok(()) => execute_tool(runtime, name, args).await,
        Err(error) => Err(error),
    };
    record_mcp_tool_audit(runtime.audit_writer, &context, name, scope, Some(&result)).await?;
    result.map_err(if invalid_params {
        ToolFailure::InvalidParams
    } else {
        ToolFailure::Gateway
    })
}

fn mcp_audit_context(
    runtime: &StdioToolRuntime<'_>,
    args: &Value,
) -> Result<crate::internal::mcp::audit::McpAuditContext, GatewayError> {
    let safe_input = crate::internal::audit::redaction::scrub_json(args.clone()).0;
    Ok(crate::internal::mcp::audit::McpAuditContext {
        user_id: runtime.user_id.clone(),
        request_id: runtime.request_id.clone().unwrap_or_default(),
        session_id: runtime.session_id.clone(),
        account_id_hash: args
            .get("account_id")
            .and_then(Value::as_str)
            .map(|account| runtime.audit_writer.compute_account_id_hash(account))
            .transpose()?,
        input_hash: crate::internal::audit::sha256_hex(
            &serde_json::to_vec(&safe_input).map_err(output_error)?,
        ),
    })
}

async fn execute_tool(
    runtime: &StdioToolRuntime<'_>,
    name: &str,
    args: &Value,
) -> Result<Value, GatewayError> {
    match name {
        "ibkr_health" => Ok(json!({ "gateway": "ok", "read_only": true })),
        "ibkr_backend_status" | "ibkr_session_requirements" => Ok(serde_json::to_value(
            runtime.backend.session_status().await?,
        )
        .map_err(output_error)?),
        "ibkr_session_renew" => {
            Ok(serde_json::to_value(runtime.backend.keepalive().await?).map_err(output_error)?)
        }
        "ibkr_kill_switch_status" => Ok(serde_json::to_value(
            runtime.audit_writer.live_kill_switch().await?,
        )
        .map_err(output_error)?),
        "ibkr_accounts_list" => {
            Ok(serde_json::to_value(runtime.backend.list_accounts().await?)
                .map_err(output_error)?)
        }
        "ibkr_account_metadata" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.account_metadata(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_account_summary" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(runtime.backend.account_summary(&account).await?)
        }
        "ibkr_pnl_daily" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.pnl_daily(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_pnl_realtime" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.pnl_realtime(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_positions_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.positions(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_portfolio_snapshot" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            super::portfolio::scoped_snapshot(runtime.backend, &account, runtime.scopes).await
        }
        "ibkr_contracts_search" => Ok(serde_json::to_value(
            runtime
                .backend
                .search_contracts(arg_string(args, "query")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_contract_resolve" => Ok(serde_json::to_value(
            runtime
                .backend
                .resolve_contract(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_snapshot" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.market_snapshot(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_historical_bars" => {
            let request = HistoricalBarsRequest {
                contract_id: parse_contract_id(arg_string(args, "contract_id")?)?,
                duration: arg_string(args, "duration")?.to_string(),
                bar_size: arg_string(args, "bar_size")?.to_string(),
                outside_regular_trading_hours: false,
            };
            Ok(
                serde_json::to_value(runtime.backend.historical_bars(&request).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_options_chain" => Ok(serde_json::to_value(
            runtime
                .backend
                .options_chain(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_option_greeks" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.option_greeks(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_market_depth" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.market_depth(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_scanner_run" => Ok(serde_json::to_value(
            runtime
                .backend
                .scanner_run(arg_string(args, "scanner_code")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_news_list" => Ok(serde_json::to_value(
            runtime
                .backend
                .news_list(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_news_article" => Ok(serde_json::to_value(
            runtime
                .backend
                .news_article(arg_string(args, "article_id")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_fundamentals_get" => Ok(serde_json::to_value(
            runtime
                .backend
                .fundamentals_get(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_session" => Ok(serde_json::to_value(
            runtime
                .backend
                .market_session(arg_string(args, "exchange")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_holidays" => Ok(serde_json::to_value(
            runtime
                .backend
                .market_holidays(arg_string(args, "exchange")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_currency_rate" => Ok(serde_json::to_value(
            runtime
                .backend
                .currency_rate(arg_string(args, "base")?, arg_string(args, "quote")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_transfer_history" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.transfer_history(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_orders_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.orders(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_orders_history" => {
            let request = parse_orders_history_request(args)?;
            Ok(
                serde_json::to_value(runtime.backend.orders_history(&request).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_order_status" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(serde_json::to_value(
                runtime
                    .backend
                    .order_status(&account, arg_string(args, "broker_order_id")?)
                    .await?,
            )
            .map_err(output_error)?)
        }
        "ibkr_executions_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.executions(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_limits_status" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            let policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                runtime.live_config,
                runtime.live_limit_policy,
            )?;
            let counts = runtime
                .audit_writer
                .session_counts(
                    &account,
                    policy
                        .frequency_limit
                        .map(|frequency| frequency.window_seconds),
                    policy
                        .session_limit
                        .as_ref()
                        .and_then(|limit| limit.max_session_notional.as_ref())
                        .map(|notional| &notional.currency),
                    policy
                        .session_limit
                        .as_ref()
                        .is_some_and(|s| s.reset_daily_utc),
                )
                .await?;
            Ok(
                serde_json::to_value(build_limits_status(account, &policy, counts)?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_audit_tail" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(100);
            Ok(serde_json::to_value(
                runtime
                    .audit_writer
                    .tail_verified(AuditTailRequest::new(limit))
                    .await?,
            )
            .map_err(output_error)?)
        }
        "ibkr_audit_export" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(100);
            Ok(serde_json::to_value(
                runtime
                    .audit_writer
                    .export_jsonl(AuditTailRequest::new(limit))
                    .await?,
            )
            .map_err(output_error)?)
        }
        PAPER_ORDER_SIMULATE_TOOL if runtime.enable_paper_simulation => {
            crate::internal::mcp::order_workflows::handle_paper_simulation(
                runtime.audit_writer,
                runtime.paper_trading_config,
                runtime.scopes,
                args,
            )
            .await
        }
        "ibkr_approvals_create" => {
            crate::internal::mcp::enforce_scope(
                runtime.scopes,
                crate::internal::auth::APPROVALS_CREATE,
            )?;
            let account_id = parse_account_id(arg_string(args, "account_id")?)?;
            let preview_id =
                crate::internal::domain::OrderPreviewId::parse(arg_string(args, "preview_id")?)?;
            let ttl_seconds = args
                .get("ttl_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(300);
            let preview_record = runtime
                .audit_writer
                .load_order_preview(&preview_id)
                .await?
                .ok_or_else(missing_mcp_approval_preview)?;
            if preview_record.validated_order.account_id != account_id {
                return Err(GatewayError::new(
                    ErrorCode::ApprovalPreviewMismatch,
                    "Approval account does not match the preview account",
                    false,
                    Some("Create the approval for the account used by the preview".to_string()),
                ));
            }
            preview_record.require_mode(crate::internal::domain::AccountMode::Paper)?;
            if preview_record.preview.expires_at <= OffsetDateTime::now_utc() {
                return Err(GatewayError::new(
                    ErrorCode::PaperApprovalRequired,
                    "Cannot approve an expired order preview",
                    false,
                    Some("Create a fresh preview before approval".to_string()),
                ));
            }
            let mut service = crate::internal::approval::ApprovalService::default();
            let approval = service.create_approval(
                preview_id,
                account_id,
                runtime.user_id.clone(),
                ttl_seconds,
            );
            runtime.audit_writer.append_approval(&approval).await?;
            serde_json::to_value(approval).map_err(output_error)
        }
        "ibkr_order_preview"
        | "ibkr_bracket_order_preview"
        | "ibkr_paper_order_submit"
        | "ibkr_paper_order_cancel"
        | "ibkr_paper_order_modify"
        | "ibkr_paper_bracket_order_submit" => {
            if name == "ibkr_paper_bracket_order_submit" {
                if !runtime.simulate_paper_groups {
                    return Err(GatewayError::new(
                        ErrorCode::BrokerCapabilityUnavailable,
                        "Selected paper writer has no broker-linked bracket capability",
                        false,
                        None,
                    ));
                }
                let account = parse_account_id(arg_string(args, "account_id")?)?;
                if !runtime.paper_trading_config.enabled
                    || !runtime
                        .paper_trading_config
                        .allowed_accounts
                        .contains(&account)
                {
                    return Err(GatewayError::new(
                        ErrorCode::PaperTradingDisabled,
                        "Paper account is not enabled in operator configuration",
                        false,
                        None,
                    ));
                }
            }
            if name == "ibkr_bracket_order_preview" || name == "ibkr_paper_bracket_order_submit" {
                let context = crate::internal::mcp::order_groups::McpOrderGroupContext {
                    backend: runtime.backend,
                    audit_writer: runtime.audit_writer,
                    live_config: runtime.live_config.clone(),
                    live_limit_policy: crate::internal::risk::LiveLimitPolicy::default(),
                    live_group_writer: &crate::internal::orders::LocalCandidateLiveGroupWriter,
                    kill_switch: runtime.audit_writer.live_kill_switch().await?,
                    migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                        runtime.live_config.paper_to_live_checklist_acknowledged,
                    ),
                };
                return crate::internal::mcp::order_groups::handle_order_group_tool(
                    &context,
                    runtime.scopes,
                    name,
                    args,
                )
                .await;
            }
            let context = crate::internal::mcp::order_workflows::McpOrderWorkflowContext {
                backend: runtime.backend,
                audit_writer: runtime.audit_writer,
            };
            let paper = crate::internal::mcp::order_workflows::McpPaperOrderRuntime {
                config: runtime.paper_trading_config,
                writer: runtime.paper_writer,
            };
            crate::internal::mcp::order_workflows::handle_order_workflow_tool_with_runtime(
                &context,
                &paper,
                runtime.scopes,
                name,
                args,
            )
            .await
        }
        "ibkr_live_order_submit"
        | "ibkr_live_order_cancel"
        | "ibkr_live_order_modify"
        | "ibkr_live_bracket_order_submit" => {
            if name == "ibkr_live_bracket_order_submit" {
                let live_policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                    runtime.live_config,
                    runtime.live_limit_policy,
                )?;
                let live_group_writer =
                    crate::internal::orders::SequentialLiveOrderGroupWriter::new(
                        runtime.live_writer,
                    );
                let context = crate::internal::mcp::order_groups::McpOrderGroupContext {
                    backend: runtime.backend,
                    audit_writer: runtime.audit_writer,
                    live_config: runtime.live_config.clone(),
                    live_limit_policy: live_policy,
                    live_group_writer: &live_group_writer,
                    kill_switch: runtime.audit_writer.live_kill_switch().await?,
                    migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                        runtime.live_config.paper_to_live_checklist_acknowledged,
                    ),
                };
                return crate::internal::mcp::order_groups::handle_order_group_tool(
                    &context,
                    runtime.scopes,
                    name,
                    args,
                )
                .await;
            }
            let live_policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                runtime.live_config,
                runtime.live_limit_policy,
            )?;
            let policy_registry = crate::internal::risk::StaticPolicyRegistry::single(live_policy);
            let context = crate::internal::mcp::live_orders::McpLiveOrderContext {
                backend: runtime.backend,
                audit_writer: runtime.audit_writer,
                writer: runtime.live_writer,
                policy_registry: &policy_registry,
                live_config: runtime.live_config.clone(),
                kill_switch: runtime.audit_writer.live_kill_switch().await?,
                migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                    runtime.live_config.paper_to_live_checklist_acknowledged,
                ),
            };
            crate::internal::mcp::live_orders::handle_live_order_tool(
                &context,
                runtime.scopes,
                name,
                args,
            )
            .await
        }
        _ => {
            let report = crate::internal::mcp::insights::find(name)
                .ok_or_else(|| unavailable_mcp_tool(name))?;
            report
                .execute(runtime.backend, runtime.audit_writer, runtime.scopes, args)
                .await
        }
    }
}

async fn record_mcp_tool_audit(
    audit_writer: &SqliteAuditWriter,
    context: &crate::internal::mcp::audit::McpAuditContext,
    tool_name: &str,
    scope: &str,
    result: Option<&Result<Value, GatewayError>>,
) -> Result<(), GatewayError> {
    let status = match result {
        Some(Ok(_)) => AuditResultStatus::Completed,
        Some(Err(error)) => AuditResultStatus::for_tool_error(error.code),
        None => AuditResultStatus::Called,
    };
    let safe_tool_name = crate::internal::audit::redaction::scrub_text(tool_name);
    let mut event = crate::internal::mcp::audit::build_contextual_mcp_tool_event(
        &safe_tool_name,
        scope,
        status,
        context,
    );
    if let Some(result) = result {
        let safe = crate::internal::audit::redaction::scrub_json(
            serde_json::to_value(result).map_err(output_error)?,
        )
        .0;
        event.output_hash = Some(crate::internal::audit::sha256_hex(
            &serde_json::to_vec(&safe).map_err(output_error)?,
        ));
        if let Err(error) = result {
            event.error_code = Some(error.code);
        }
    }
    audit_writer.append(&event).await
}

fn unavailable_mcp_tool(name: &str) -> GatewayError {
    if crate::internal::mcp::is_forbidden_tool_name(name) {
        return crate::internal::mcp::refuse_forbidden_tool(name);
    }
    GatewayError::new(
        ErrorCode::ReadonlyWriteForbidden,
        format!("MCP tool {name} is not available on this MCP transport"),
        false,
        Some("Use a registered MCP tool with the required scope".to_string()),
    )
}

fn arg_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, GatewayError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid_mcp_request(&format!("Missing MCP argument: {key}")))
}

fn parse_orders_history_request(args: &Value) -> Result<OrdersHistoryRequest, GatewayError> {
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(100)
        .clamp(
            OrdersHistoryRequest::MIN_LIMIT,
            OrdersHistoryRequest::MAX_LIMIT,
        );
    Ok(OrdersHistoryRequest {
        account_id,
        from: parse_optional_rfc3339(args, "from")?,
        to: parse_optional_rfc3339(args, "to")?,
        status: parse_optional_order_status(args)?,
        limit,
    })
}

fn parse_optional_rfc3339(
    args: &Value,
    key: &str,
) -> Result<Option<time::OffsetDateTime>, GatewayError> {
    let Some(value) = args.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map(Some)
        .map_err(|_| invalid_mcp_request(&format!("{key} must be an RFC3339 timestamp")))
}

fn parse_optional_order_status(args: &Value) -> Result<Option<ReadOnlyOrderStatus>, GatewayError> {
    let Some(value) = args.get("status").and_then(Value::as_str) else {
        return Ok(None);
    };
    let status = match value {
        "open" => ReadOnlyOrderStatus::Open,
        "filled" => ReadOnlyOrderStatus::Filled,
        "cancelled" | "canceled" => ReadOnlyOrderStatus::Cancelled,
        "unknown" => ReadOnlyOrderStatus::Unknown,
        _ => {
            return Err(invalid_mcp_request(
                "status must be open, filled, cancelled, or unknown",
            ));
        }
    };
    Ok(Some(status))
}

fn build_limits_status(
    account_id: crate::internal::domain::AccountId,
    policy: &crate::internal::risk::LiveLimitPolicy,
    counts: crate::internal::audit::LiveRateCounts,
) -> Result<crate::internal::risk::LimitsStatus, GatewayError> {
    let remaining_window_orders = policy
        .frequency_limit
        .map(|limit| limit.max_orders.saturating_sub(counts.submitted_in_window));
    let remaining_session_orders = policy.session_limit.as_ref().map(|limit| {
        limit
            .max_orders_per_session
            .saturating_sub(counts.submitted_in_session)
    });
    let remaining_session_notional = match (
        policy
            .session_limit
            .as_ref()
            .and_then(|limit| limit.max_session_notional.as_ref()),
        counts.session_notional.as_ref(),
    ) {
        (Some(max), Some(used)) if max.currency == used.currency => {
            Some(crate::internal::domain::Money {
                amount: (max.amount - used.amount).max(rust_decimal::Decimal::ZERO),
                currency: max.currency.clone(),
            })
        }
        (Some(max), None) => Some(max.clone()),
        _ => None,
    };
    Ok(crate::internal::risk::LimitsStatus {
        account_id,
        policy_id: policy.policy_id.clone(),
        submitted_in_window: counts.submitted_in_window,
        submitted_in_session: counts.submitted_in_session,
        session_notional: counts.session_notional,
        remaining_window_orders,
        remaining_session_orders,
        remaining_session_notional,
        timestamp: time::OffsetDateTime::now_utc(),
    })
}

fn invalid_mcp_request(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Send a valid MCP tools/call request".to_string()),
    )
}

fn invalid_http_request(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Send a valid HTTP MCP request".to_string()),
    )
}

fn output_error(_error: serde_json::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::OutputUnsafe,
        "Failed to serialize MCP tool result",
        false,
        Some("Retry the MCP request".to_string()),
    )
}

fn missing_mcp_approval_preview() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "MCP approval creation requires an existing order preview",
        false,
        Some("Call ibkr_order_preview and pass its preview_id".to_string()),
    )
}

fn io_error(_error: std::io::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerBackendUnavailable,
        "MCP stdio transport failed",
        true,
        Some("Restart the MCP client connection".to_string()),
    )
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": crate::internal::audit::redaction::scrub_text(message)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::audit::{AuditHmacKey, AuditTailRequest};
    use crate::internal::auth::{
        ACCOUNTS_READ, APPROVALS_CREATE, HEALTH_READ, ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW, ScopeSet,
    };
    use crate::internal::backend::{FakeBackend, FakeFixtureStore};
    use crate::internal::config::LiveTradingConfig;
    use crate::internal::domain::{ErrorCode, GatewayError, OrderPreviewId};
    use crate::internal::orders::LocalCandidateLiveWriter;
    use std::sync::Arc;

    async fn test_writer() -> Result<SqliteAuditWriter, GatewayError> {
        let key = Arc::new(AuditHmacKey::ephemeral()?);
        SqliteAuditWriter::connect("sqlite::memory:", key).await
    }

    fn fake_backend() -> FakeBackend {
        FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"))
    }

    async fn stdio_request(
        backend: &FakeBackend,
        writer: &SqliteAuditWriter,
        scopes: &ScopeSet,
        request: &Value,
    ) -> Option<Value> {
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let runtime = StdioToolRuntime {
            backend,
            audit_writer: writer,
            scopes,
            user_id: LocalUserId::from_static("mcp-test"),
            request_id: None,
            session_id: SessionId::new(),
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            enable_paper_simulation: false,
        };
        handle_stdio_request(&runtime, request).await
    }

    fn mcp_text_payload(response: &Value) -> Result<Value, GatewayError> {
        let Some(text) = response["result"]["content"][0]["text"].as_str() else {
            return Err(GatewayError::new(
                ErrorCode::OutputUnsafe,
                "MCP response did not include text content",
                false,
                None,
            ));
        };
        serde_json::from_str(text).map_err(|_| {
            GatewayError::new(
                ErrorCode::OutputUnsafe,
                "MCP response text was not valid JSON",
                false,
                None,
            )
        })
    }

    #[tokio::test]
    async fn an_existing_mcp_runtime_observes_operator_gate_changes()
    -> Result<(), Box<dyn std::error::Error>> {
        let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let scopes = ScopeSet::read_only([crate::internal::auth::HEALTH_READ])?;
        let config = LiveTradingConfig::default();
        let runtime = StdioToolRuntime {
            backend: &backend,
            audit_writer: &audit,
            scopes: &scopes,
            user_id: LocalUserId::from_static("operator"),
            request_id: Some(crate::internal::domain::RequestId::new()),
            session_id: SessionId::new(),
            live_config: &config,
            live_writer: &LocalCandidateLiveWriter,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            enable_paper_simulation: false,
        };
        let request = json!({"params":{"name":"ibkr_kill_switch_status","arguments":{}}});
        assert_eq!(call_tool(&runtime, &request).await?["state"], "closed");
        audit
            .set_live_kill_switch(&crate::cli::commands::orders_live::kill_switch(true))
            .await?;
        assert_eq!(call_tool(&runtime, &request).await?["state"], "open");
        audit
            .set_live_kill_switch(&crate::cli::commands::orders_live::kill_switch(false))
            .await?;
        assert_eq!(call_tool(&runtime, &request).await?["state"], "closed");
        Ok(())
    }

    #[tokio::test]
    async fn mcp_approval_refusals_are_not_classified_as_execution_failures()
    -> Result<(), GatewayError> {
        use crate::internal::audit::{AuditDecision, AuditEventType};
        let writer = test_writer().await?;
        let context = crate::internal::mcp::audit::McpAuditContext {
            user_id: LocalUserId::from_static("mcp-test"),
            request_id: RequestId::new(),
            session_id: SessionId::new(),
            account_id_hash: None,
            input_hash: "test".into(),
        };
        for code in [
            ErrorCode::ApprovalPreviewMismatch,
            ErrorCode::ApprovalConsumed,
        ] {
            let result = Err(GatewayError::new(code, "Refused", false, None));
            record_mcp_tool_audit(
                &writer,
                &context,
                "ibkr_paper_order_submit",
                ORDERS_PAPER_SUBMIT,
                Some(&result),
            )
            .await?;
            let tail = writer.tail_verified(AuditTailRequest::new(1)).await?;
            let event = &tail.events[0].event;
            assert_eq!(event.error_code, Some(code));
            assert_eq!(event.event_type, AuditEventType::ToolRefused);
            assert_eq!(event.decision, AuditDecision::Refuse);
            assert_eq!(event.result_status, AuditResultStatus::Refused);
        }
        Ok(())
    }

    #[tokio::test]
    async fn transport_audit_records_call_and_result_with_identity_and_hashes()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([crate::internal::auth::PORTFOLIO_READ])?;
        let request = json!({"jsonrpc":"2.0", "id":42, "method":"tools/call",
            "params":{"name":"ibkr_account_summary", "arguments":{"account_id":"DU1234567"}}});
        let response = stdio_request(&backend, &writer, &scopes, &request)
            .await
            .ok_or("response")?;
        assert!(response.get("result").is_some());
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(tail.events.len(), 2);
        let completed = &tail.events[0].event;
        let called = &tail.events[1].event;
        assert_eq!(
            called.event_type,
            crate::internal::audit::AuditEventType::ToolCalled
        );
        assert_eq!(
            completed.event_type,
            crate::internal::audit::AuditEventType::ToolCompleted
        );
        assert_eq!(called.user_id.as_str(), "mcp-test");
        assert_eq!(called.user_id, completed.user_id);
        assert_eq!(called.session_id, completed.session_id);
        assert_eq!(called.request_id, completed.request_id);
        assert_eq!(
            called.account_id_hash,
            Some(writer.compute_account_id_hash("DU1234567")?)
        );
        assert_eq!(called.account_id_hash, completed.account_id_hash);
        assert!(called.input_hash.is_some());
        assert_eq!(called.input_hash, completed.input_hash);
        assert!(called.output_hash.is_none());
        assert!(completed.output_hash.is_some());
        assert!(!serde_json::to_string(&tail)?.contains("synthetic-input-secret"));
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_audit_refuses_before_preview_side_effect()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let pool = writer.test_pool();
        sqlx_core::query::query("DROP TABLE audit_events")
            .execute(pool)
            .await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;
        let response = stdio_request(&backend, &writer, &scopes, &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{"name":"ibkr_order_preview", "arguments":{"account_id":"DU1234567", "symbol":"AAPL", "side":"buy", "quantity":"1", "order_type":"limit", "time_in_force":"day", "limit_price":"100"}}})).await.ok_or("response")?;
        assert!(response.get("error").is_some());
        let (count,): (i64,) =
            sqlx_core::query_as::query_as("SELECT COUNT(*) FROM order_preview_records")
                .fetch_one(pool)
                .await?;
        assert_eq!(
            count, 0,
            "preview was persisted before the audit precondition"
        );
        Ok(())
    }

    #[cfg(feature = "unstable-internal-test-support")]
    #[tokio::test]
    async fn remote_audit_correlates_callers_and_records_auth_and_scope_denials()
    -> Result<(), Box<dyn std::error::Error>> {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use hmac::{Hmac, Mac};
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let config = RemoteMcpConfig {
            enabled: true,
            resource: Some(url::Url::parse("https://gateway.example/mcp")?),
            issuer: Some(url::Url::parse("https://issuer.example/")?),
            jwks_url: Some(url::Url::parse("https://issuer.example/jwks")?),
            audiences: vec!["https://gateway.example/mcp".to_string()],
            allowed_scopes: vec![
                HEALTH_READ.to_string(),
                ACCOUNTS_READ.to_string(),
                crate::internal::auth::PORTFOLIO_READ.to_string(),
            ],
            token_id_hmac_secret: Some("synthetic-token-fingerprint-secret".to_string()),
            ..RemoteMcpConfig::default()
        };
        let jwks_url = config.jwks_url.clone().ok_or("jwks")?;
        let jwks = crate::internal::oauth::Jwks {
            keys: vec![crate::internal::oauth::Jwk {
                kid: Some("synthetic-test-key".to_string()),
                kty: "oct".to_string(),
                alg: Some("HS256".to_string()),
                k: Some(URL_SAFE_NO_PAD.encode(b"synthetic-jwt-signing-key")),
                n: None,
                e: None,
            }],
        };
        let mut cache = crate::internal::oauth::JwksCache::default();
        cache.insert(&jwks_url, jwks, OffsetDateTime::now_utc());
        let cache = tokio::sync::Mutex::new(cache);
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url,
            jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let mut bearer_tokens = Vec::new();
        for (subject, scope, tool, expected_status) in [
            (
                "alice",
                crate::internal::auth::PORTFOLIO_READ,
                "ibkr_account_summary",
                200,
            ),
            (
                "bob",
                crate::internal::auth::PORTFOLIO_READ,
                "ibkr_account_summary",
                200,
            ),
            ("scope-denied", HEALTH_READ, "ibkr_accounts_list", 403),
            ("unknown-tool", HEALTH_READ, "synthetic_unknown_tool", 200),
        ] {
            let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
                &json!({"alg":"HS256", "kid":"synthetic-test-key"}),
            )?);
            let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"sub":subject, "iss":"https://issuer.example/",
                "aud":"https://gateway.example/mcp", "exp":(OffsetDateTime::now_utc()+time::Duration::minutes(5)).unix_timestamp(), "scope":scope}))?);
            let signing_input = format!("{header}.{claims}");
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"synthetic-jwt-signing-key")?;
            mac.update(signing_input.as_bytes());
            let token = format!(
                "{signing_input}.{}",
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            );
            bearer_tokens.push(token.clone());
            let request_id = RequestId::new();
            let session_id = SessionId::new();
            let headers = BTreeMap::from([
                ("authorization".to_string(), format!("Bearer {token}")),
                ("x-request-id".to_string(), request_id.as_uuid().to_string()),
                (
                    "mcp-session-id".to_string(),
                    session_id.as_uuid().to_string(),
                ),
            ]);
            let response = handle_http_request(&runtime, &cache, ParsedHttpRequest {method:"POST".to_string(),path:"/mcp".to_string(), headers,
                body:serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":tool, "arguments":{"account_id":"DU1234567"}}}))?}).await;
            assert_eq!(
                response.status,
                expected_status,
                "{subject}: {}",
                String::from_utf8_lossy(&response.body)
            );
            let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
            let events = tail
                .events
                .iter()
                .filter(|record| record.event.request_id == request_id)
                .collect::<Vec<_>>();
            assert_eq!(events.len(), 3, "{subject}");
            for record in &events {
                assert_eq!(
                    record.event.user_id.as_str(),
                    format!("https://issuer.example/:{subject}")
                );
                assert_eq!(record.event.session_id, session_id);
                assert!(record.event.input_hash.is_some());
            }
            assert_eq!(
                events[2].event.event_type,
                crate::internal::audit::AuditEventType::RemoteAuthSucceeded
            );
            assert_eq!(
                events[1].event.event_type,
                crate::internal::audit::AuditEventType::ToolCalled
            );
            if subject == "scope-denied" {
                assert_eq!(
                    events[0].event.result_status,
                    AuditResultStatus::DeniedScope
                );
            }
        }
        let response = handle_http_request(
            &runtime,
            &cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: "/mcp".to_string(),
                headers: BTreeMap::from([(
                    "authorization".to_string(),
                    "Bearer synthetic-invalid-bearer".to_string(),
                )]),
                body: serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}))?,
            },
        )
        .await;
        assert_eq!(response.status, 401);
        let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
        assert_eq!(
            tail.events[0].event.event_type,
            crate::internal::audit::AuditEventType::RemoteAuthDenied
        );
        let rendered = serde_json::to_string(&tail)?;
        assert!(!rendered.contains("synthetic-invalid-bearer"));
        for token in bearer_tokens {
            assert!(!rendered.contains(&token));
        }
        Ok(())
    }

    #[tokio::test]
    async fn tools_call_validates_schema_before_preview_side_effects()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;
        let base = json!({"account_id":"DU1234567", "symbol":"AAPL", "side":"buy", "quantity":"1",
            "order_type":"limit", "time_in_force":"day", "limit_price":"100"});
        for (field, value) in [
            ("unknown_flag", json!(true)),
            ("quantity", json!(1)),
            ("limit_price", json!(100)),
            ("time_in_force", json!("gtc")),
            ("quantity", json!("abc")),
        ] {
            let mut args = base.clone();
            args[field] = value;
            let response = stdio_request(
                &backend,
                &writer,
                &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
                "params":{"name":"ibkr_order_preview", "arguments":args}}),
            )
            .await
            .ok_or("response")?;
            assert!(
                response.get("error").is_some(),
                "accepted malformed {field}"
            );
        }
        let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
        assert_eq!(
            tail.events
                .iter()
                .filter(|record| record.event.result_status == AuditResultStatus::Completed)
                .count(),
            0
        );
        // The request still has a received and terminal audit event for every refusal.
        assert_eq!(tail.events.len(), 10);
        Ok(())
    }

    async fn parse_wire_request(raw: Vec<u8>) -> Result<ParsedHttpRequest, GatewayError> {
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(io_error)?;
        let address = listener.local_addr().map_err(io_error)?;
        let client = async {
            let mut stream = TcpStream::connect(address).await.map_err(io_error)?;
            stream.write_all(&raw).await.map_err(io_error)?;
            stream.shutdown().await.map_err(io_error)
        };
        let server = async {
            let (mut stream, _) = listener.accept().await.map_err(io_error)?;
            read_http_request(&mut stream).await
        };
        let (sent, parsed) = tokio::join!(client, server);
        sent?;
        parsed
    }

    #[tokio::test]
    async fn http_framing_rejects_ambiguous_lengths_and_oversized_terminated_headers()
    -> Result<(), GatewayError> {
        for request in [
            "POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_string(),
            "POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_string(),
            format!(
                "POST /mcp HTTP/1.1\r\nX-Padding: {}\r\n\r\n",
                "a".repeat(MAX_HTTP_HEADER_BYTES)
            ),
            "POST /mcp HTTP/1.1 EXTRA\r\n\r\n".to_string(),
        ] {
            assert!(parse_wire_request(request.into_bytes()).await.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn listener_survives_slow_malformed_and_disconnected_clients()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let config = RemoteMcpConfig {
            bind_address: address.to_string(),
            ..RemoteMcpConfig::default()
        };
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url: url::Url::parse("https://issuer.example/jwks")?,
            jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        let clients = async {
            // A closed peer must not terminate the listener's accept loop.
            drop(TcpStream::connect(address).await?);
            for incomplete in [
                b"POST /mcp HTTP/1.1\r\n".as_slice(),
                b"POST /mcp HTTP/1.1\r\nContent-Length: 100\r\n\r\n{}".as_slice(),
            ] {
                let mut slow = TcpStream::connect(address).await?;
                slow.write_all(incomplete).await?;
                let mut response = Vec::new();
                tokio::time::timeout(Duration::from_millis(500), slow.read_to_end(&mut response))
                    .await??;
                assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 408"));
            }
            for (request, status) in [
                ("GET /mcp HTTP/1.1\r\nAccept: text/event-stream\r\n\r\n".to_string(),405),
                ("POST /mcp HTTP/1.1\r\nMCP-Protocol-Version: 2099-01-01\r\nContent-Length: 0\r\n\r\n".to_string(),400),
                ("POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_string(), 400),
                ("GET /.well-known/oauth-protected-resource HTTP/1.1\r\nOrigin: https://attacker.example\r\n\r\n".to_string(), 403),
                ("POST /mcp HTTP/1.1\r\nContent-Length: 2\r\n\r\n[]".to_string(), 400),
                ("GET /.well-known/oauth-protected-resource HTTP/1.1\r\n\r\n".to_string(), 200),
                (format!("GET /.well-known/oauth-protected-resource HTTP/1.1\r\nOrigin: http://localhost:{}\r\n\r\n", address.port()), 200),
            ] {
                let mut stream = TcpStream::connect(address).await?;
                stream.write_all(request.as_bytes()).await?;
                let mut response = Vec::new();
                tokio::time::timeout(Duration::from_millis(500), stream.read_to_end(&mut response)).await??;
                assert!(String::from_utf8_lossy(&response).starts_with(&format!("HTTP/1.1 {status}")), "{}", String::from_utf8_lossy(&response));
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            result = serve_http_listener(&runtime, &cache, listener,
                HttpConnectionTimeouts {read:Duration::from_millis(30), write:Duration::from_millis(30)}) => {
                result?;
                Err("listener exited after client failure".into())
            }
            result = clients => result,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn slow_http_reader_cannot_hold_a_response_write_forever()
    -> Result<(), Box<dyn std::error::Error>> {
        // Allow the header and part of the body through, then apply deterministic
        // backpressure independent of the platform's TCP send buffer.
        const CAPACITY: usize = 128;
        let (mut client, mut stream) = tokio::io::duplex(CAPACITY);
        let deadline = Duration::from_millis(25);
        let start = tokio::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            write_http_response_with_timeout(
                &mut stream,
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: vec![b'x'; CAPACITY * 2],
                },
                deadline,
            ),
        )
        .await?;
        assert_eq!(
            result.err().map(|error| error.code),
            Some(ErrorCode::BrokerBackendUnavailable)
        );
        assert!(start.elapsed() >= deadline);
        drop(stream);
        let mut partial = Vec::new();
        client.read_to_end(&mut partial).await?;
        assert_eq!(partial.len(), CAPACITY);
        assert!(partial.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(partial.ends_with(b"xxx"));
        Ok(())
    }

    #[test]
    fn malformed_jsonrpc_envelopes_and_foreign_origins_are_rejected() {
        for body in [
            json!([]),
            json!({}),
            json!({"jsonrpc":"1.0","id":1,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":null,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":true,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":[]}),
        ] {
            assert!(!valid_jsonrpc_request(&body));
        }
        let config = RemoteMcpConfig::default();
        for origin in [
            "null",
            "https://attacker.example",
            "http://localhost.attacker.example",
            "http://localhost:9999",
            "http://localhost:8080/path",
        ] {
            assert!(!http_origin_allowed(
                &config,
                &BTreeMap::from([("origin".to_string(), origin.to_string())])
            ));
        }
    }

    #[tokio::test]
    async fn common_maintenance_ticks_refresh_session_and_reconcile_orders_without_sleep()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        writer
            .upsert_live_order_pending(&crate::internal::orders::LiveOrderLifecycleRecord {
                account_id: crate::internal::domain::AccountId::from_static("DU1234567"),
                broker_order_id: crate::internal::domain::BrokerOrderId::from_static("123"),
                status: crate::internal::orders::LiveOrderLifecycleStatus::Submitted,
                notional: None,
                execution_correlation: None,
                updated_at: OffsetDateTime::now_utc(),
            })
            .await?;
        let report = run_reconciliation_tick(&backend, &writer).await?;
        assert_eq!(report.scanned, 1);
        assert_eq!(report.transitions, 1);
        assert_eq!(
            writer.pending_live_orders().await?[0].last_status,
            crate::internal::orders::LiveOrderLifecycleStatus::Open
        );
        let session = run_keepalive_tick(&backend, &writer).await?;
        assert_eq!(
            session.status,
            crate::internal::domain::BrokerSessionVisibility::Usable
        );
        assert!(session.last_keepalive_at.is_some());
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(
            tail.events[0].event.event_type,
            crate::internal::audit::AuditEventType::BackendSessionChecked
        );
        assert_eq!(tail.events[0].event.user_id.as_str(), "mcp-maintenance");
        assert_eq!(
            tail.events[0].event.request_id,
            tail.events[1].event.request_id
        );
        assert_eq!(BROKER_KEEPALIVE_INTERVAL, Duration::from_secs(60));
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_stdio_read_keeps_partial_bytes_and_enforces_frame_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, reader) = tokio::io::duplex(128);
        let mut reader = tokio::io::BufReader::new(reader);
        let mut buffer = Vec::new();
        writer.write_all(b"{\"jsonrpc\":").await?;
        tokio::select! {
            biased;
            result = read_bounded_stdio_frame(&mut reader, &mut buffer) => { result?; return Err("partial frame unexpectedly completed".into()); }
            _ = std::future::ready(()) => {}
        }
        assert_eq!(buffer, b"{\"jsonrpc\":");
        writer
            .write_all(b"\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await?;
        let frame = read_bounded_stdio_frame(&mut reader, &mut buffer)
            .await?
            .ok_or("frame")?;
        let request: Value = serde_json::from_slice(&frame)?;
        assert!(valid_jsonrpc_request(&request));
        assert!(buffer.is_empty());
        let mut oversized = tokio::io::BufReader::new(std::io::Cursor::new(vec![
            b'a';
            MAX_STDIO_FRAME_BYTES
                + 100
        ]));
        assert!(
            read_bounded_stdio_frame(&mut oversized, &mut buffer)
                .await
                .is_err()
        );
        assert_eq!(buffer.len(), MAX_STDIO_FRAME_BYTES + 1);
        Ok(())
    }

    #[tokio::test]
    async fn initialize_negotiates_supported_versions_and_falls_back_consistently()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        for version in SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .copied()
            .chain(["2099-01-01"])
        {
            let response = stdio_request(&backend, &writer, &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":version}}))
                .await.ok_or("initialize response")?;
            let expected = if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
                version
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            assert_eq!(response["result"]["protocolVersion"], expected);
        }
        let invalid = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{}}),
        )
        .await
        .ok_or("invalid response")?;
        assert_eq!(invalid["error"]["code"], -32602);
        let malformed = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"1.0", "id":1, "method":"tools/list"}),
        )
        .await
        .ok_or("malformed response")?;
        assert_eq!(malformed["error"]["code"], -32600);
        let ping = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"ping"}),
        )
        .await
        .ok_or("ping response")?;
        assert_eq!(ping["result"], json!({}));
        Ok(())
    }

    #[test]
    fn business_error_hints_never_repeat_credentials_or_local_paths() {
        for action in [
            "Bearer synthetic-private",
            "/home/synthetic-private/ibkr",
            "refresh_token synthetic-private",
        ] {
            let error = GatewayError::new(
                ErrorCode::BrokerBackendUnavailable,
                "Broker unavailable",
                true,
                Some(action.to_string()),
            );
            let response = tool_failure_response(json!(1), error.into());
            assert_eq!(response["result"]["isError"], true);
            assert_eq!(response["result"]["_meta"]["retryable"], true);
            assert!(response["result"]["_meta"]["user_action"].is_null());
            assert!(!response.to_string().contains("synthetic-private"));
        }
    }

    #[tokio::test]
    async fn mcp_distinguishes_protocol_errors_from_business_and_broker_failures()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_paper([
            HEALTH_READ,
            crate::internal::auth::MARKETDATA_READ,
            ORDERS_PREVIEW,
            APPROVALS_CREATE,
            crate::internal::auth::PORTFOLIO_READ,
        ])?;
        for (name, arguments) in [
            ("synthetic_unknown_tool", json!({})),
            (
                "ibkr_order_preview",
                json!({"account_id":"DU1234567", "quantity":2}),
            ),
        ] {
            let response = stdio_request(&backend, &writer, &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name, "arguments":arguments}})).await.ok_or("response")?;
            assert_eq!(response["error"]["code"], -32602, "{name}");
            assert!(response.get("result").is_none());
        }
        for (name, arguments, code) in [
            (
                "ibkr_contract_resolve",
                json!({"symbol":"AMBIG"}),
                "InputAmbiguousContract",
            ),
            (
                "ibkr_approvals_create",
                json!({"account_id":"DU1234567", "preview_id":OrderPreviewId::new().as_uuid().to_string()}),
                "PaperApprovalRequired",
            ),
        ] {
            let response = stdio_request(&backend, &writer, &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name, "arguments":arguments}})).await.ok_or("response")?;
            assert!(response.get("error").is_none(), "{response}");
            assert_eq!(response["result"]["isError"], true);
            assert_eq!(response["result"]["_meta"]["retryable"], false);
            if name == "ibkr_approvals_create" {
                let action = response["result"]["_meta"]["user_action"]
                    .as_str()
                    .ok_or("user action")?;
                assert!(action.contains("ibkr_order_preview"));
                assert!(
                    response["result"]["content"][0]["text"]
                        .as_str()
                        .ok_or("text")?
                        .contains(action)
                );
            }
            assert!(
                response["result"]["content"][0]["text"]
                    .as_str()
                    .ok_or("text")?
                    .contains(code)
            );
        }
        let unavailable = FakeBackend::new(FakeFixtureStore::new(
            "/home/synthetic-broker-error-private-path",
        ));
        let response = stdio_request(&unavailable, &writer, &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"ibkr_account_summary", "arguments":{"account_id":"DU1234567"}}})).await.ok_or("response")?;
        assert_eq!(response["result"]["isError"], true);
        assert!(response.get("error").is_none());
        assert!(!serde_json::to_string(&response)?.contains("synthetic-broker-error-private-path"));
        Ok(())
    }

    #[tokio::test]
    async fn tools_list_only_advertises_locally_enabled_scopes() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        let Some(response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list"
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not produce a response",
                false,
                None,
            ));
        };

        let Some(tools) = response["result"]["tools"].as_array() else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not return an array",
                false,
                None,
            ));
        };
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap_or_default())
            .collect::<Vec<_>>();

        assert!(names.contains(&"ibkr_health"));
        assert!(!names.contains(&"ibkr_accounts_list"));
        assert!(!names.contains(&"ibkr_order_preview"));
        Ok(())
    }

    #[tokio::test]
    async fn tools_list_advertises_preview_when_scope_is_enabled() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_preview([HEALTH_READ, ORDERS_PREVIEW])?;
        let Some(response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/list"
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not produce a response",
                false,
                None,
            ));
        };

        let Some(tools) = response["result"]["tools"].as_array() else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not return an array",
                false,
                None,
            ));
        };
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap_or_default())
            .collect::<Vec<_>>();

        assert!(names.contains(&"ibkr_health"));
        assert!(names.contains(&"ibkr_order_preview"));
        Ok(())
    }

    #[tokio::test]
    async fn tools_call_routes_order_preview_and_paper_submit() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_paper([
            HEALTH_READ,
            ORDERS_PREVIEW,
            APPROVALS_CREATE,
            ORDERS_PAPER_SUBMIT,
        ])?;
        let Some(preview_response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_order_preview",
                    "arguments": {
                        "account_id": "DU1234567",
                        "symbol": "AAPL",
                        "side": "buy",
                        "quantity": "1",
                        "order_type": "limit",
                        "limit_price": "100",
                        "time_in_force": "day"
                    }
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce a preview response",
                false,
                None,
            ));
        };
        let preview_payload = mcp_text_payload(&preview_response)?;
        let Some(preview_id) = preview_payload["preview_id"].as_str() else {
            return Err(GatewayError::new(
                ErrorCode::OutputUnsafe,
                "preview response did not include preview_id",
                false,
                None,
            ));
        };
        let _preview_id = OrderPreviewId::parse(preview_id)?;

        let Some(approval_response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_approvals_create",
                    "arguments": {
                        "account_id": "DU1234567",
                        "preview_id": preview_id,
                        "ttl_seconds": 300
                    }
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce an approval response",
                false,
                None,
            ));
        };
        let approval_payload = mcp_text_payload(&approval_response)?;
        let Some(approval_id) = approval_payload["approval_id"].as_str() else {
            return Err(GatewayError::new(
                ErrorCode::OutputUnsafe,
                "approval response did not include approval_id",
                false,
                None,
            ));
        };

        let Some(submit_response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_paper_order_submit",
                    "arguments": {
                        "account_id": "DU1234567",
                        "approval_id": approval_id,
                        "idempotency_key": "mcp-paper-submit-key"
                    }
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce a paper submit response",
                false,
                None,
            ));
        };
        let submit_payload = mcp_text_payload(&submit_response)?;
        assert_eq!(submit_payload["broker_order_id"], "paper-order-local");
        Ok(())
    }

    #[tokio::test]
    async fn approvals_create_requires_existing_preview() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_paper([APPROVALS_CREATE])?;
        let response = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 15,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_approvals_create",
                    "arguments": {
                        "account_id": "DU1234567",
                        "preview_id": OrderPreviewId::new().as_uuid().to_string(),
                        "ttl_seconds": 300
                    }
                }
            }),
        )
        .await
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce an approval refusal response",
                false,
                None,
            )
        })?;

        assert_eq!(response["result"]["isError"], true);
        let message = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(message.contains("PaperApprovalRequired"));
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(tail.events.len(), 2);
        assert_eq!(
            tail.events[0].event.error_code,
            Some(ErrorCode::PaperApprovalRequired)
        );
        Ok(())
    }

    #[tokio::test]
    async fn tools_call_denies_missing_scope_before_backend_and_audits() -> Result<(), GatewayError>
    {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        let Some(response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_accounts_list",
                    "arguments": {}
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce a response",
                false,
                None,
            ));
        };

        assert!(response.get("error").is_some());
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(tail.events.len(), 2);
        let event = &tail.events[0].event;
        assert_eq!(event.tool_name.as_deref(), Some("ibkr_accounts_list"));
        assert_eq!(event.scopes, vec![ACCOUNTS_READ.to_string()]);
        assert_eq!(event.error_code, Some(ErrorCode::AuthMissingScope));
        assert_eq!(
            event.event_type,
            crate::internal::audit::AuditEventType::ToolDeniedScope
        );
        Ok(())
    }

    #[tokio::test]
    async fn initialized_notification_has_no_stdio_response() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        let response = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }),
        )
        .await;

        assert!(response.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn http_transport_applies_rate_limit_before_routing() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let jwks_url =
            url::Url::parse("https://auth.example.com/.well-known/jwks.json").map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "test JWKS URL did not parse",
                    false,
                    None,
                )
            })?;
        let config = RemoteMcpConfig {
            jwks_url: Some(jwks_url.clone()),
            ..RemoteMcpConfig::default()
        };
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url,
            jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        let headers = std::collections::BTreeMap::from([(
            "x-forwarded-for".to_string(),
            "203.0.113.10".to_string(),
        )]);

        for _ in 0..120 {
            let response = handle_http_request(
                &runtime,
                &jwks_cache,
                ParsedHttpRequest {
                    method: "POST".to_string(),
                    path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                    headers: headers.clone(),
                    body: b"not-json".to_vec(),
                },
            )
            .await;
            assert_eq!(response.status, 400);
        }

        let response = handle_http_request(
            &runtime,
            &jwks_cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                headers,
                body: b"not-json".to_vec(),
            },
        )
        .await;
        assert_eq!(response.status, 429);
        Ok(())
    }

    #[tokio::test]
    async fn http_transport_uses_configured_rate_limit() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let jwks_url =
            url::Url::parse("https://auth.example.com/.well-known/jwks.json").map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "test JWKS URL did not parse",
                    false,
                    None,
                )
            })?;
        let config = RemoteMcpConfig {
            jwks_url: Some(jwks_url.clone()),
            rate_limit_max_requests: 2,
            rate_limit_window_seconds: 60,
            ..RemoteMcpConfig::default()
        };
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url,
            jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        let headers = std::collections::BTreeMap::from([(
            "x-forwarded-for".to_string(),
            "203.0.113.20".to_string(),
        )]);

        for _ in 0..2 {
            let response = handle_http_request(
                &runtime,
                &jwks_cache,
                ParsedHttpRequest {
                    method: "POST".to_string(),
                    path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                    headers: headers.clone(),
                    body: b"not-json".to_vec(),
                },
            )
            .await;
            assert_eq!(response.status, 400);
        }

        let response = handle_http_request(
            &runtime,
            &jwks_cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                headers,
                body: b"not-json".to_vec(),
            },
        )
        .await;
        assert_eq!(response.status, 429);
        Ok(())
    }

    #[test]
    fn http_connection_limit_rejects_when_active_count_reaches_configured_cap() {
        let config = RemoteMcpConfig {
            max_connections: 2,
            ..RemoteMcpConfig::default()
        };

        assert!(!http_connection_limit_reached(&config, 1));
        assert!(http_connection_limit_reached(&config, 2));

        let response = http_connection_limit_response(&config);
        assert_eq!(response.status, 503);
        let body: serde_json::Value =
            serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null);
        assert_eq!(
            body.get("error").and_then(serde_json::Value::as_str),
            Some("connection_limit_reached")
        );
        assert_eq!(
            body.get("max_connections")
                .and_then(serde_json::Value::as_u64),
            Some(2)
        );
    }

    #[tokio::test]
    async fn http_connection_poller_does_not_wait_for_earlier_pending_connection()
    -> Result<(), GatewayError> {
        let mut connections: Vec<HttpConnectionFuture<'_>> = vec![
            Box::pin(async { std::future::pending::<Result<(), GatewayError>>().await }),
            Box::pin(async { Ok(()) }),
        ];

        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            poll_one_http_connection(&mut connections),
        )
        .await
        .map_err(|_| {
            GatewayError::new(
                ErrorCode::BrokerBackendUnavailable,
                "HTTP connection poller waited on a pending connection",
                true,
                None,
            )
        })??;

        assert_eq!(connections.len(), 1);
        Ok(())
    }
}

#[cfg(all(test, feature = "unstable-internal-test-support"))]
mod runtime_regression_tests {
    use super::*;
    use crate::internal::{
        audit::AuditHmacKey,
        auth::LOCAL_SCOPES,
        backend::{FakeBackend, FakeFixtureStore},
        config::PaperTradingConfig,
        domain::{AccountId, AssetClass, CurrencyCode, Money, Quantity},
        orders::{LocalCandidateLiveWriter, LocalCandidatePaperWriter},
        risk::{LiveFrequencyLimit, LiveLimitPolicy, LiveSessionLimit},
    };
    use rust_decimal::Decimal;
    use std::sync::Arc;

    struct Harness {
        backend: FakeBackend,
        audit: SqliteAuditWriter,
        scopes: ScopeSet,
        live: LiveTradingConfig,
        policy: LiveLimitPolicy,
        paper: PaperTradingConfig,
        remote: RemoteMcpConfig,
    }

    impl Harness {
        async fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let usd = CurrencyCode::new("USD").ok_or("currency")?;
            let money = |amount| Money {
                amount: Decimal::from(amount),
                currency: usd.clone(),
            };
            Ok(Self {
                backend: FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi")),
                audit: SqliteAuditWriter::connect(
                    "sqlite::memory:",
                    Arc::new(AuditHmacKey::ephemeral()?),
                )
                .await?,
                scopes: ScopeSet::local_with_live(LOCAL_SCOPES.iter().copied())?,
                live: LiveTradingConfig {
                    enabled: false,
                    allowed_accounts: vec![AccountId::from_static("U1234567")],
                    risk_policy_id: Some("runtime-regression".to_string()),
                    paper_to_live_checklist_acknowledged: true,
                    ..LiveTradingConfig::default()
                },
                policy: LiveLimitPolicy {
                    policy_id: "runtime-regression".to_string(),
                    enabled: true,
                    max_quantity: Some(Quantity::new(Decimal::from(100))),
                    max_notional: Some(money(100_000)),
                    allowed_symbols: vec!["AAPL".to_string()],
                    allowed_asset_classes: vec![AssetClass::Stock],
                    frequency_limit: Some(LiveFrequencyLimit {
                        max_orders: 10,
                        window_seconds: 60,
                    }),
                    session_limit: Some(LiveSessionLimit {
                        reset_daily_utc: false,
                        max_orders_per_session: 100,
                        max_session_notional: Some(money(1_000_000)),
                    }),
                    max_price_deviation_bps: Some(500),
                    max_quote_age_seconds: Some(30),
                },
                paper: PaperTradingConfig {
                    enabled: true,
                    allowed_accounts: vec![AccountId::from_static("DU1234567")],
                },
                remote: RemoteMcpConfig {
                    enabled: true,
                    bind_address: "127.0.0.1:0".to_string(),
                    resource: Some(url::Url::parse("https://gateway.example/mcp")?),
                    issuer: Some(url::Url::parse("https://issuer.example/")?),
                    jwks_url: Some(url::Url::parse("https://issuer.example/jwks")?),
                    audiences: vec!["https://gateway.example/mcp".to_string()],
                    allowed_scopes: LOCAL_SCOPES
                        .iter()
                        .map(|scope| (*scope).to_string())
                        .collect(),
                    token_id_hmac_secret: Some(
                        "synthetic-runtime-audit-secret-synthetic-only-0123456789".to_string(),
                    ),
                    ..RemoteMcpConfig::default()
                },
            })
        }

        fn tools(&self) -> StdioToolRuntime<'_> {
            StdioToolRuntime {
                backend: &self.backend,
                audit_writer: &self.audit,
                scopes: &self.scopes,
                user_id: LocalUserId::from_static("runtime-regression"),
                request_id: None,
                session_id: SessionId::new(),
                live_config: &self.live,
                live_writer: &LocalCandidateLiveWriter,
                live_limit_policy: Some(&self.policy),
                paper_writer: &LocalCandidatePaperWriter,
                paper_trading_config: &self.paper,
                simulate_paper_groups: true,
                enable_paper_simulation: false,
            }
        }

        fn http(&self) -> Result<HttpServeRuntime<'_>, Box<dyn std::error::Error>> {
            Ok(HttpServeRuntime {
                backend: &self.backend,
                audit_writer: &self.audit,
                live_config: &self.live,
                live_writer: &LocalCandidateLiveWriter,
                live_limit_policy: Some(&self.policy),
                paper_writer: &LocalCandidatePaperWriter,
                paper_trading_config: &self.paper,
                simulate_paper_groups: true,
                config: &self.remote,
                jwks_url: self.remote.jwks_url.clone().ok_or("JWKS URL")?,
                jwks_client: crate::internal::oauth::JwksHttpClient::with_defaults()?,
                rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                    &self.remote,
                ),
            })
        }

        async fn call(
            &self,
            name: &str,
            arguments: Value,
        ) -> Result<Value, Box<dyn std::error::Error>> {
            handle_stdio_request(
                &self.tools(),
                &json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":arguments}}),
            )
            .await
            .ok_or_else(|| "missing MCP response".into())
        }
    }

    #[tokio::test]
    async fn every_read_route_returns_its_broker_fixture_and_correlated_audit()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        for (name, args, fixture) in [
            (
                "ibkr_backend_status",
                json!({}),
                "session_status_usable.json",
            ),
            (
                "ibkr_session_requirements",
                json!({}),
                "session_status_usable.json",
            ),
            ("ibkr_session_renew", json!({}), "tickle_success.json"),
            ("ibkr_accounts_list", json!({}), "accounts_success.json"),
            (
                "ibkr_account_metadata",
                json!({"account_id":"DU1234567"}),
                "account_metadata.json",
            ),
            (
                "ibkr_account_summary",
                json!({"account_id":"DU1234567"}),
                "portfolio_snapshot.json",
            ),
            (
                "ibkr_pnl_daily",
                json!({"account_id":"DU1234567"}),
                "pnl_daily.json",
            ),
            (
                "ibkr_pnl_realtime",
                json!({"account_id":"DU1234567"}),
                "pnl_realtime.json",
            ),
            (
                "ibkr_positions_list",
                json!({"account_id":"DU1234567"}),
                "positions_list.json",
            ),
            (
                "ibkr_portfolio_snapshot",
                json!({"account_id":"DU1234567"}),
                "portfolio_snapshot.json",
            ),
            (
                "ibkr_contracts_search",
                json!({"query":"AAPL"}),
                "contracts_search_stock_etf.json",
            ),
            (
                "ibkr_market_snapshot",
                json!({"contract_id":"265598"}),
                "market_snapshot_live.json",
            ),
            (
                "ibkr_historical_bars",
                json!({"contract_id":"265598","duration":"1d","bar_size":"1min"}),
                "historical_bars.json",
            ),
            (
                "ibkr_options_chain",
                json!({"symbol":"AAPL"}),
                "options_chain.json",
            ),
            (
                "ibkr_option_greeks",
                json!({"contract_id":"265598"}),
                "option_greeks.json",
            ),
            (
                "ibkr_market_depth",
                json!({"contract_id":"265598"}),
                "market_depth.json",
            ),
            (
                "ibkr_scanner_run",
                json!({"scanner_code":"TOP_PERC_GAIN"}),
                "scanner_run.json",
            ),
            ("ibkr_news_list", json!({"symbol":"AAPL"}), "news_list.json"),
            (
                "ibkr_news_article",
                json!({"article_id":"news-1"}),
                "news_article.json",
            ),
            (
                "ibkr_fundamentals_get",
                json!({"symbol":"AAPL"}),
                "fundamentals_get.json",
            ),
            (
                "ibkr_market_session",
                json!({"exchange":"NYSE"}),
                "market_session.json",
            ),
            (
                "ibkr_market_holidays",
                json!({"exchange":"NYSE"}),
                "market_holidays.json",
            ),
            (
                "ibkr_currency_rate",
                json!({"base":"EUR","quote":"USD"}),
                "currency_rate.json",
            ),
            (
                "ibkr_transfer_history",
                json!({"account_id":"DU1234567"}),
                "transfer_history.json",
            ),
            (
                "ibkr_orders_list",
                json!({"account_id":"DU1234567"}),
                "orders_list.json",
            ),
            (
                "ibkr_order_status",
                json!({"account_id":"DU1234567","broker_order_id":"123"}),
                "order_status.json",
            ),
            (
                "ibkr_executions_list",
                json!({"account_id":"DU1234567"}),
                "executions_list.json",
            ),
        ] {
            let response = harness.call(name, args).await?;
            assert_eq!(response["result"]["isError"], false, "{name}: {response}");
            let expected: Value = serde_json::from_str(&std::fs::read_to_string(
                std::path::Path::new("tests/fixtures/cpapi").join(fixture),
            )?)?;
            assert_eq!(
                response["result"]["structuredContent"]["data"], expected,
                "{name}"
            );
            let tail = harness
                .audit
                .tail_verified(AuditTailRequest::new(2))
                .await?;
            assert_eq!(tail.events.len(), 2);
            assert_eq!(tail.events[0].event.tool_name.as_deref(), Some(name));
            assert_eq!(
                tail.events[0].event.result_status,
                AuditResultStatus::Completed
            );
            assert_eq!(
                tail.events[0].event.request_id,
                tail.events[1].event.request_id
            );
        }
        let resolved = harness
            .call("ibkr_contract_resolve", json!({"symbol":"AAPL"}))
            .await?;
        assert_eq!(
            resolved["result"]["structuredContent"]["data"]["contract_id"],
            "265598"
        );
        let gate = harness.call("ibkr_kill_switch_status", json!({})).await?;
        assert_eq!(
            gate["result"]["structuredContent"]["data"]["state"],
            "closed"
        );
        let history=harness.call("ibkr_orders_history",json!({"account_id":"DU1234567","from":"2026-05-01T00:00:00Z","to":"2026-06-01T00:00:00Z","status":"filled","limit":1})).await?;
        assert_eq!(history["result"]["isError"], false);
        assert_eq!(
            history["result"]["structuredContent"]["data"]["orders"][0]["status"],
            "filled"
        );
        for tool in ["ibkr_audit_tail", "ibkr_audit_export"] {
            let response = harness.call(tool, json!({"limit":3})).await?;
            assert_eq!(response["result"]["isError"], false, "{tool}: {response}");
        }
        let limits = harness
            .call("ibkr_limits_status", json!({"account_id":"DU1234567"}))
            .await?;
        let data = &limits["result"]["structuredContent"]["data"];
        assert_eq!(data["remaining_window_orders"], 10);
        assert_eq!(data["remaining_session_orders"], 100);
        assert_eq!(data["remaining_session_notional"]["amount"], "1000000");
        Ok(())
    }
    fn signed_headers(
        overrides: Value,
    ) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use hmac::{Hmac, Mac};
        let mut claims = json!({"iss":"https://issuer.example/","aud":"https://gateway.example/mcp","sub":"regression-caller",
            "exp":(OffsetDateTime::now_utc()+time::Duration::minutes(10)).unix_timestamp(),
            "scope":LOCAL_SCOPES.join(" ")});
        claims
            .as_object_mut()
            .ok_or("claims")?
            .extend(overrides.as_object().ok_or("overrides")?.clone());
        let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
            &json!({"alg":"HS256","kid":"regression-key"}),
        )?);
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let input = format!("{header}.{payload}");
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"synthetic-regression-signature-key")?;
        mac.update(input.as_bytes());
        Ok(BTreeMap::from([(
            "authorization".to_string(),
            format!(
                "Bearer {input}.{}",
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            ),
        )]))
    }

    fn cached_keys(
        harness: &Harness,
    ) -> Result<tokio::sync::Mutex<crate::internal::oauth::JwksCache>, Box<dyn std::error::Error>>
    {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let mut cache = crate::internal::oauth::JwksCache::default();
        cache.insert(
            harness.remote.jwks_url.as_ref().ok_or("JWKS URL")?,
            crate::internal::oauth::Jwks {
                keys: vec![crate::internal::oauth::Jwk {
                    kid: Some("regression-key".to_string()),
                    kty: "oct".to_string(),
                    alg: Some("HS256".to_string()),
                    k: Some(URL_SAFE_NO_PAD.encode(b"synthetic-regression-signature-key")),
                    n: None,
                    e: None,
                }],
            },
            OffsetDateTime::now_utc(),
        );
        Ok(tokio::sync::Mutex::new(cache))
    }

    fn http_request(
        path: &str,
        headers: BTreeMap<String, String>,
        body: Value,
    ) -> Result<ParsedHttpRequest, serde_json::Error> {
        Ok(ParsedHttpRequest {
            method: "POST".to_string(),
            path: path.to_string(),
            headers,
            body: serde_json::to_vec(&body)?,
        })
    }

    fn response_body(response: &HttpResponse) -> Result<Value, serde_json::Error> {
        serde_json::from_slice(&response.body)
    }

    #[tokio::test]
    async fn unauthenticated_initialize_challenges_without_contacting_unavailable_jwks()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        // Keep an HTTPS destination open without serving it: fetching JWKS here
        // would time out, and accepting a socket would prove an unwanted fetch.
        let issuer = std::net::TcpListener::bind("127.0.0.1:0")?;
        issuer.set_nonblocking(true)?;
        let mut runtime = harness.http()?;
        runtime.jwks_url = url::Url::parse(&format!("https://{}/jwks", issuer.local_addr()?))?;
        runtime.jwks_client =
            crate::internal::oauth::JwksHttpClient::new(Duration::from_millis(30), 64 * 1024)?;
        let cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        for (index, authorization) in [
            None,
            Some("Basic synthetic-discovery-secret"),
            Some("Bearer "),
            Some("Bearer synthetic-not-a-jwt"),
            Some("Bearer header..signature"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut headers = BTreeMap::from([(
                "x-request-id".to_string(),
                uuid::Uuid::from_u128(index as u128 + 1).to_string(),
            )]);
            if let Some(value) = authorization {
                headers.insert("authorization".to_string(), value.to_string());
            }
            let response = handle_http_request(
                &runtime,
                &cache,
                http_request(
                    "/mcp",
                    headers,
                    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
                )?,
            )
            .await;
            assert_eq!(response.status, 401, "header case {index}");
            assert!(
                response
                    .headers
                    .get("www-authenticate")
                    .is_some_and(|challenge| challenge.contains(
                        "https://gateway.example/.well-known/oauth-protected-resource/mcp"
                    ))
            );
            let rendered = String::from_utf8_lossy(&response.body);
            assert!(!rendered.contains("synthetic-"));
            assert!(!rendered.contains("header..signature"));
            assert_eq!(
                issuer
                    .accept()
                    .err()
                    .ok_or("JWKS fetch attempted before bearer validation")?
                    .kind(),
                std::io::ErrorKind::WouldBlock,
            );
        }
        let tail = harness
            .audit
            .tail_verified(AuditTailRequest::new(10))
            .await?;
        assert_eq!(tail.events.len(), 5, "every denial must be durably audited");
        assert!(
            tail.events
                .iter()
                .all(|row| row.event.result_status == AuditResultStatus::DeniedAuth)
        );
        for index in 1..=5 {
            assert!(
                tail.events
                    .iter()
                    .any(|row| row.event.request_id.as_uuid() == uuid::Uuid::from_u128(index))
            );
        }
        let rendered = serde_json::to_string(&tail)?;
        assert!(!rendered.contains("synthetic-"));
        assert!(!rendered.contains("header..signature"));
        Ok(())
    }

    #[tokio::test]
    async fn path_aware_discovery_is_public_without_a_working_issuer()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let mut runtime = harness.http()?;
        runtime.jwks_url = url::Url::parse("http://unavailable.example/jwks")?;
        let cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        for path in [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
        ] {
            let response = handle_http_request(
                &runtime,
                &cache,
                ParsedHttpRequest {
                    method: "GET".to_string(),
                    path: path.to_string(),
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                },
            )
            .await;
            assert_eq!(response.status, 200, "{path}");
            let metadata = response_body(&response)?;
            assert_eq!(metadata["resource"], "https://gateway.example/mcp");
            assert_eq!(
                metadata["authorization_servers"],
                json!(["https://issuer.example/"])
            );
        }
        assert!(
            harness
                .audit
                .tail_verified(AuditTailRequest::new(10))
                .await?
                .events
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn http_auth_routing_and_discovery_fail_closed_with_safe_responses()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let runtime = harness.http()?;
        let cache = cached_keys(&harness)?;
        let healthy = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_health","arguments":{}}});
        let unknown = handle_http_request(
            &runtime,
            &cache,
            http_request("/not-mcp", BTreeMap::new(), healthy.clone())?,
        )
        .await;
        assert_eq!(unknown.status, 404);
        let invalid_json = handle_http_request(
            &runtime,
            &cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: "/mcp".to_string(),
                headers: BTreeMap::new(),
                body: b"{".to_vec(),
            },
        )
        .await;
        assert_eq!(invalid_json.status, 400);
        assert_eq!(response_body(&invalid_json)?["error"]["code"], -32700);
        let missing = handle_http_request(
            &runtime,
            &cache,
            http_request("/mcp", BTreeMap::new(), healthy.clone())?,
        )
        .await;
        assert_eq!(missing.status, 401);
        assert!(missing.headers.contains_key("www-authenticate"));
        for (claims, code) in [
            (
                json!({"iss":"https://unexpected.example/"}),
                "AUTH_INVALID_ISSUER",
            ),
            (
                json!({"aud":"https://unexpected.example/mcp"}),
                "AUTH_INVALID_AUDIENCE",
            ),
            (json!({"exp":0}), "AUTH_TOKEN_EXPIRED"),
        ] {
            let response = handle_http_request(
                &runtime,
                &cache,
                http_request("/mcp", signed_headers(claims)?, healthy.clone())?,
            )
            .await;
            assert_eq!(response.status, 401);
            assert_eq!(response_body(&response)?["error"], code);
            assert!(!String::from_utf8_lossy(&response.body).contains("Bearer "));
        }
        let accepted = handle_http_request(
            &runtime,
            &cache,
            http_request(
                "/mcp",
                signed_headers(json!({}))?,
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            )?,
        )
        .await;
        assert_eq!(accepted.status, 202);
        assert!(accepted.body.is_empty());
        let initialized=handle_http_request(&runtime,&cache,http_request("/mcp",signed_headers(json!({}))?,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}))?).await;
        assert_eq!(initialized.status, 200);
        assert_eq!(
            response_body(&initialized)?["result"]["protocolVersion"],
            "2025-11-25"
        );
        let tail = harness
            .audit
            .tail_verified(AuditTailRequest::new(30))
            .await?;
        assert!(
            tail.events
                .iter()
                .any(|row| row.event.result_status == AuditResultStatus::DeniedAuth)
        );
        assert!(
            tail.events
                .iter()
                .any(|row| row.event.result_status == AuditResultStatus::Authenticated)
        );
        assert!(!serde_json::to_string(&tail)?.contains("Bearer "));
        // A bad discovery document and an unavailable discovery endpoint have distinct safe 503s.
        let mut invalid = crate::internal::oauth::JwksCache::default();
        invalid.insert(
            &runtime.jwks_url,
            crate::internal::oauth::Jwks { keys: vec![] },
            OffsetDateTime::now_utc(),
        );
        let response = handle_http_request(
            &runtime,
            &tokio::sync::Mutex::new(invalid),
            http_request("/mcp", signed_headers(json!({}))?, healthy.clone())?,
        )
        .await;
        assert_eq!(response.status, 503);
        assert_eq!(
            response_body(&response)?["message"],
            "Remote MCP cannot prepare token validation"
        );
        let mut unavailable = harness.http()?;
        unavailable.jwks_url = url::Url::parse("http://issuer.example/jwks")?;
        let response = handle_http_request(
            &unavailable,
            &tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default()),
            http_request("/mcp", signed_headers(json!({}))?, healthy)?,
        )
        .await;
        assert_eq!(response.status, 503);
        assert_eq!(
            response_body(&response)?["message"],
            "Remote MCP cannot fetch JWKS"
        );
        Ok(())
    }

    #[tokio::test]
    async fn discovery_describes_effects_for_every_tool_including_the_demo()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut harness = Harness::new().await?;
        harness.live.enabled = true;
        let mut runtime = harness.tools();
        runtime.enable_paper_simulation = true;
        let response = handle_stdio_request(
            &runtime,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .await
        .ok_or("missing tools")?;
        let tools = response["result"]["tools"].as_array().ok_or("tools")?;
        for tool in tools {
            let description = tool["description"].as_str().ok_or("missing description")?;
            assert!(!description.is_empty() && !description.starts_with("Unclassified"));
            let annotations = &tool["annotations"];
            assert!(annotations["scope"].is_string());
            for hint in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(annotations[hint].is_boolean(), "{} {hint}", tool["name"]);
            }
        }
        for (name, read_only, destructive, open_world) in [
            ("ibkr_health", true, false, false),
            ("ibkr_accounts_list", true, false, true),
            ("ibkr_session_renew", false, false, true),
            ("ibkr_order_preview", false, false, true),
            ("ibkr_approvals_create", false, false, false),
            (PAPER_ORDER_SIMULATE_TOOL, true, false, false),
            ("ibkr_paper_order_submit", false, true, true),
            ("ibkr_paper_bracket_order_submit", false, true, false),
            ("ibkr_live_order_cancel", false, true, true),
            ("ibkr_live_order_modify", false, true, true),
            ("ibkr_live_order_submit", false, true, true),
            ("ibkr_live_bracket_order_submit", false, true, true),
        ] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .ok_or("missing tool")?;
            let hints = &tool["annotations"];
            assert_eq!(hints["readOnlyHint"], read_only, "{name}");
            assert_eq!(hints["destructiveHint"], destructive, "{name}");
            assert_eq!(hints["idempotentHint"], read_only, "{name}");
            assert_eq!(hints["openWorldHint"], open_world, "{name}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn both_transports_list_paper_bracket_submission_only_for_local_candidates()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::auth::ORDERS_PAPER_SUBMIT;
        use crate::internal::mcp::server::{http_summary, stdio_summary};
        let mut harness = Harness::new().await?;
        harness.scopes = ScopeSet::local_with_paper([ORDERS_PAPER_SUBMIT])?;
        harness.remote.allowed_scopes = vec![ORDERS_PAPER_SUBMIT.to_string()];
        let cache = cached_keys(&harness)?;
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        for simulate_groups in [false, true] {
            let mut stdio = harness.tools();
            stdio.simulate_paper_groups = simulate_groups;
            let mut http = harness.http()?;
            http.simulate_paper_groups = simulate_groups;
            let response = handle_http_request(
                &http,
                &cache,
                http_request("/mcp", signed_headers(json!({}))?, request.clone())?,
            )
            .await;
            assert_eq!(response.status, 200);
            let mut expected = vec!["ibkr_paper_order_submit"];
            if simulate_groups {
                expected.push("ibkr_paper_bracket_order_submit");
            }
            assert_eq!(
                stdio_summary(&harness.scopes, stdio.capabilities()).tools,
                expected
            );
            assert_eq!(
                http_summary(&harness.remote, stdio.capabilities())?.tools,
                expected
            );
            for listing in [
                handle_stdio_request(&stdio, &request)
                    .await
                    .ok_or("stdio listing")?,
                response_body(&response)?,
            ] {
                let listed = listing["result"]["tools"]
                    .as_array()
                    .ok_or("tools")?
                    .iter()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect::<Vec<_>>();
                assert_eq!(listed, expected);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn restricted_analytics_enforce_scopes_in_discovery_and_direct_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::auth::{ORDERS_PREVIEW, PORTFOLIO_READ};
        let mut harness = Harness::new().await?;
        harness.scopes = ScopeSet::local_with_preview([PORTFOLIO_READ, ORDERS_PREVIEW])?;
        let response = handle_stdio_request(
            &harness.tools(),
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}),
        )
        .await
        .ok_or("missing tools/list")?;
        let tools = response["result"]["tools"]
            .as_array()
            .ok_or("missing tools")?;
        let performance = tools
            .iter()
            .find(|t| t["name"] == "ibkr_portfolio_performance")
            .ok_or("missing performance")?;
        let properties = &performance["inputSchema"]["properties"];
        assert!(properties.get("account_id").is_some());
        assert!(properties.get("benchmark_contract_id").is_none());
        for (name, args) in [
            (
                "ibkr_order_impact",
                json!({"account_id":"DU1234567","preview_id":"0197a413-1142-7f10-8f02-d111ac494103"}),
            ),
            (
                "ibkr_transactions_history",
                json!({"account_id":"DU1234567","contract_id":"265598","currency":"USD"}),
            ),
            ("ibkr_portfolio_exposure", json!({"account_id":"DU1234567"})),
            ("ibkr_market_snapshots", json!({"contract_ids":["265598"]})),
            (
                "ibkr_portfolio_performance",
                json!({"account_id":"DU1234567","benchmark_contract_id":"265598"}),
            ),
        ] {
            if name != "ibkr_portfolio_performance" {
                assert!(tools.iter().all(|t| t["name"] != name), "{name}");
            }
            let denied = harness.call(name, args).await?;
            assert_eq!(denied["error"]["code"], -32000, "{name}: {denied}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn transport_descriptions_use_the_same_scopes_and_order_as_discovery()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::{
            auth::ACCOUNTS_READ,
            mcp::server::{http_summary, stdio_summary},
        };
        let mut harness = Harness::new().await?;
        harness.scopes = ScopeSet::read_only([ACCOUNTS_READ])?;
        harness.remote.allowed_scopes = vec![ACCOUNTS_READ.to_string()];
        let response = handle_stdio_request(
            &harness.tools(),
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}),
        )
        .await
        .ok_or("missing tools/list")?;
        let listed = response["result"]["tools"]
            .as_array()
            .ok_or("missing tools")?
            .iter()
            .map(|tool| &tool["name"])
            .collect::<Vec<_>>();
        assert_eq!(listed.len(), 2);
        for summary in [
            stdio_summary(&harness.scopes, harness.tools().capabilities()),
            http_summary(&harness.remote, harness.tools().capabilities())?,
        ] {
            assert_eq!(json!(summary.tools), json!(listed));
            assert!(summary.status.contains(" 2 "));
        }
        assert!(
            http_summary(&harness.remote, harness.tools().capabilities())?
                .status
                .contains("OAuth scopes")
        );
        Ok(())
    }

    #[tokio::test]
    async fn serve_options_reject_unsafe_modes_and_keep_descriptions_side_effect_free()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut harness = Harness::new().await?;
        let options =
            |transport, describe, enable_remote_mcp, open_live_kill_switch| McpServeOptions {
                transport,
                describe,
                enable_remote_mcp,
                bind: "127.0.0.1:0",
                remote_mcp_config: &harness.remote,
                json: true,
                live_reconciler_interval_seconds: 5,
                open_live_kill_switch,
                live_limit_policy: Some(&harness.policy),
                paper_writer: &LocalCandidatePaperWriter,
                paper_trading_config: &harness.paper,
                simulate_paper_groups: false,
                enable_paper_simulation: false,
            };
        for (transport, enable_remote, open, code) in [
            ("unsupported", false, false, ErrorCode::ConfigInvalid),
            ("http", false, false, ErrorCode::ConfigRemoteMcpForbidden),
            ("stdio", false, true, ErrorCode::ConfigInvalid),
        ] {
            let error = serve(
                &harness.backend,
                &harness.audit,
                &harness.scopes,
                &harness.live,
                &LocalCandidateLiveWriter,
                options(transport, false, enable_remote, open),
            )
            .await
            .err()
            .ok_or("unsafe mode accepted")?;
            assert_eq!(error.code, code);
        }
        for transport in ["http", "stdio"] {
            serve(
                &harness.backend,
                &harness.audit,
                &harness.scopes,
                &harness.live,
                &LocalCandidateLiveWriter,
                options(transport, true, true, true),
            )
            .await?;
        }
        assert!(!harness.audit.live_kill_switch().await?.is_open());
        harness.remote.enabled = false;
        let options = McpServeOptions {
            transport: "http",
            describe: false,
            enable_remote_mcp: true,
            bind: "127.0.0.1:0",
            remote_mcp_config: &harness.remote,
            json: false,
            live_reconciler_interval_seconds: 5,
            open_live_kill_switch: false,
            live_limit_policy: Some(&harness.policy),
            paper_writer: &LocalCandidatePaperWriter,
            paper_trading_config: &harness.paper,
            simulate_paper_groups: false,
            enable_paper_simulation: false,
        };
        let error = serve(
            &harness.backend,
            &harness.audit,
            &harness.scopes,
            &harness.live,
            &LocalCandidateLiveWriter,
            options,
        )
        .await
        .err()
        .ok_or("disabled remote mode accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigRemoteMcpForbidden);
        Ok(())
    }

    #[tokio::test]
    async fn public_http_serve_binds_handles_metadata_and_preserves_a_closed_gate()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut harness = Harness::new().await?;
        let reserved = TcpListener::bind("127.0.0.1:0").await?;
        let address = reserved.local_addr()?;
        harness.remote.bind_address = address.to_string();
        let mut options = McpServeOptions {
            transport: "http",
            describe: false,
            enable_remote_mcp: true,
            bind: &harness.remote.bind_address,
            remote_mcp_config: &harness.remote,
            json: true,
            live_reconciler_interval_seconds: 5,
            open_live_kill_switch: true,
            live_limit_policy: Some(&harness.policy),
            paper_writer: &LocalCandidatePaperWriter,
            paper_trading_config: &harness.paper,
            simulate_paper_groups: false,
            enable_paper_simulation: false,
        };
        harness.live.enabled = true;
        let health = ScopeSet::read_only([crate::internal::auth::HEALTH_READ])?;
        let err = serve(
            &harness.backend,
            &harness.audit,
            &health,
            &harness.live,
            &LocalCandidateLiveWriter,
            McpServeOptions { ..options },
        )
        .await
        .err()
        .ok_or("startup opened gate")?;
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(!harness.audit.live_kill_switch().await?.is_open());
        options.open_live_kill_switch = false;
        // Binding errors are reported without replacing the already-open listener.
        let error = serve_http(
            &harness.backend,
            &harness.audit,
            &harness.live,
            &LocalCandidateLiveWriter,
            &options,
            &harness.remote,
        )
        .await
        .err()
        .ok_or("second bind succeeded")?;
        assert_eq!(error.code, ErrorCode::BrokerBackendUnavailable);
        drop(reserved);
        harness.live.enabled = true;
        let clients = async {
            let mut connected = None;
            for _ in 0..100 {
                if let Ok(stream) = TcpStream::connect(address).await {
                    connected = Some(stream);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let mut stream = connected.ok_or("HTTP listener did not bind")?;
            stream.write_all(b"GET /.well-known/oauth-protected-resource HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
            let mut response = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response))
                .await??;
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200"));
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            result=serve(&harness.backend,&harness.audit,&harness.scopes,&harness.live,&LocalCandidateLiveWriter,options)=>{result?;return Err("listener exited unexpectedly".into());}
            result=clients=>result?,
        }
        assert!(!harness.audit.live_kill_switch().await?.is_open());
        let missing = RemoteMcpConfig::default();
        let options = McpServeOptions {
            transport: "http",
            describe: false,
            enable_remote_mcp: true,
            bind: "127.0.0.1:0",
            remote_mcp_config: &missing,
            json: false,
            live_reconciler_interval_seconds: 5,
            open_live_kill_switch: false,
            live_limit_policy: Some(&harness.policy),
            paper_writer: &LocalCandidatePaperWriter,
            paper_trading_config: &harness.paper,
            simulate_paper_groups: false,
            enable_paper_simulation: false,
        };
        assert_eq!(
            serve_http(
                &harness.backend,
                &harness.audit,
                &harness.live,
                &LocalCandidateLiveWriter,
                &options,
                &missing
            )
            .await
            .err()
            .ok_or("missing discovery accepted")?
            .code,
            ErrorCode::ConfigInvalid
        );
        Ok(())
    }
    fn single_preview_args(account: &str) -> Value {
        json!({"account_id":account,"symbol":"AAPL","side":"buy","quantity":"1","order_type":"limit","time_in_force":"day","limit_price":"100"})
    }

    fn successful_data(response: Value) -> Result<Value, Box<dyn std::error::Error>> {
        if response["result"]["isError"] != false {
            return Err(format!("unexpected MCP error: {response}").into());
        }
        Ok(response["result"]["structuredContent"]["data"].clone())
    }

    #[tokio::test]
    async fn paper_simulation_requires_the_local_opt_in_and_both_scopes()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::auth::{ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW};
        use crate::internal::mcp::server::{http_summary, stdio_summary};
        let harness = Harness::new().await?;
        let name = PAPER_ORDER_SIMULATE_TOOL;
        let preview = successful_data(
            harness
                .call("ibkr_order_preview", single_preview_args("DU1234567"))
                .await?,
        )?;
        let args = json!({"preview_id":preview["preview_id"]});
        let denied = harness.call(name, args.clone()).await?;
        assert_eq!(denied["error"]["code"], -32602);
        assert!(registry::find_local_tool_schema(name).is_none());
        assert!(
            !http_summary(&harness.remote, harness.tools().capabilities())?
                .tools
                .iter()
                .any(|tool| tool == name)
        );
        for missing in [ORDERS_PREVIEW, ORDERS_PAPER_SUBMIT] {
            let scopes = ScopeSet::local_with_paper([missing])?;
            assert!(registry::paper_simulation_schema(&scopes, true).is_none());
        }

        let mut runtime = harness.tools();
        runtime.enable_paper_simulation = true;
        let listed = handle_stdio_request(
            &runtime,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .await
        .ok_or("missing tools")?;
        let tools = listed["result"]["tools"].as_array().ok_or("tools")?;
        assert_eq!(tools.iter().filter(|tool| tool["name"] == name).count(), 1);
        assert_eq!(
            tools.len(),
            stdio_summary(runtime.scopes, runtime.capabilities())
                .tools
                .len()
        );
        let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":name,"arguments":args}});
        let result = successful_data(
            handle_stdio_request(&runtime, &request)
                .await
                .ok_or("simulation")?,
        )?;
        assert_eq!(result["simulation"], true);
        assert_eq!(result["broker_submitted"], false);
        assert_eq!(result["preview_id"], preview["preview_id"]);
        Ok(())
    }

    #[tokio::test]
    async fn bad_arguments_name_the_schema_field_without_echoing_input()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let mut order = single_preview_args("DU1234567");
        order["quantity"] = json!(987654321);
        for (name, args, expected) in [
            ("ibkr_account_summary", json!({}), "account_id"),
            ("ibkr_order_preview", order, "quantity"),
            ("ibkr_audit_tail", json!({"limit":"private-value"}), "limit"),
            (
                "ibkr_approvals_create",
                json!({"account_id":"DU1234567", "preview_id":"private-value"}),
                "preview_id",
            ),
            (
                "ibkr_health",
                json!({"private-field":"private-value"}),
                "unexpected",
            ),
        ] {
            let response = harness.call(name, args).await?;
            assert_eq!(response["error"]["code"], -32602);
            let message = response["error"]["message"].as_str().ok_or("message")?;
            assert!(message.contains(expected), "{message}");
            for secret in ["987654321", "private-value", "private-field", "DU1234567"] {
                assert!(!response.to_string().contains(secret));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn paper_approval_refuses_a_live_preview_for_the_same_account()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::internal::domain::{AccountMode, OrderPreviewId};
        let harness = Harness::new().await?;
        let account = "DU1234567";
        let preview = successful_data(
            harness
                .call("ibkr_order_preview", single_preview_args(account))
                .await?,
        )?;
        assert_eq!(preview["account_mode"], "paper");
        let id = OrderPreviewId::parse(preview["preview_id"].as_str().ok_or("preview")?)?;
        let mut record = harness
            .audit
            .load_order_preview(&id)
            .await?
            .ok_or("stored preview")?;
        record.preview.preview_id = OrderPreviewId::new();
        record.validated_order.preview_id = record.preview.preview_id.clone();
        let refused = harness
            .audit
            .append_order_preview_for_mode(
                &record.preview,
                &record.validated_order,
                AccountMode::Unknown,
            )
            .await
            .err()
            .ok_or("stored unknown mode")?;
        assert_eq!(refused.code, ErrorCode::OrderValidationFailed);
        harness
            .audit
            .append_order_preview_for_mode(
                &record.preview,
                &record.validated_order,
                AccountMode::Live,
            )
            .await?;
        let response = harness
            .call(
                "ibkr_approvals_create",
                json!({
                    "account_id":account,"preview_id":record.preview.preview_id
                }),
            )
            .await?;
        assert_eq!(
            response["result"]["_meta"]["code"],
            "APPROVAL_PREVIEW_MISMATCH"
        );
        let count: i64 =
            sqlx_core::query_scalar::query_scalar("SELECT COUNT(*) FROM approval_records")
                .fetch_one(harness.audit.test_pool())
                .await?;
        assert_eq!(count, 0);
        Ok(())
    }

    #[tokio::test]
    async fn approval_routes_bind_accounts_expiry_and_allow_paper_lifecycle_operations()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let preview = successful_data(
            harness
                .call("ibkr_order_preview", single_preview_args("DU1234567"))
                .await?,
        )?;
        let preview_id = crate::internal::domain::OrderPreviewId::parse(
            preview["preview_id"].as_str().ok_or("preview")?,
        )?;
        let mismatch = harness
            .call(
                "ibkr_approvals_create",
                json!({"account_id":"DU7654321","preview_id":preview_id.as_uuid().to_string()}),
            )
            .await?;
        assert_eq!(mismatch["result"]["isError"], true);
        assert!(
            mismatch["result"]["content"][0]["text"]
                .as_str()
                .ok_or("text")?
                .contains("ApprovalPreviewMismatch")
        );
        let approval=successful_data(harness.call("ibkr_approvals_create",json!({"account_id":"DU1234567","preview_id":preview_id.as_uuid().to_string(),"ttl_seconds":600})).await?)?;
        assert_eq!(approval["approved_by"], "runtime-regression");
        let submitted=successful_data(harness.call("ibkr_paper_order_submit",json!({"account_id":"DU1234567","approval_id":approval["approval_id"],"idempotency_key":"regression-paper-submit"})).await?)?;
        assert_eq!(submitted["broker_order_id"], "paper-order-local");
        let modified=successful_data(harness.call("ibkr_paper_order_modify",json!({"account_id":"DU1234567","broker_order_id":"123","idempotency_key":"regression-paper-modify","quantity":"2"})).await?)?;
        assert_eq!(modified["broker_order_id"], "123");
        let cancelled=successful_data(harness.call("ibkr_paper_order_cancel",json!({"account_id":"DU1234567","broker_order_id":"123","idempotency_key":"regression-paper-cancel"})).await?)?;
        assert_eq!(cancelled["broker_order_id"], "123");
        let mut expired = harness
            .audit
            .load_order_preview(&preview_id)
            .await?
            .ok_or("stored preview")?;
        expired.preview.preview_id = crate::internal::domain::OrderPreviewId::new();
        expired.validated_order.preview_id = expired.preview.preview_id.clone();
        expired.preview.expires_at = OffsetDateTime::now_utc() - time::Duration::seconds(1);
        expired.validated_order.expires_at = expired.preview.expires_at;
        harness
            .audit
            .append_order_preview(&expired.preview, &expired.validated_order)
            .await?;
        let response=harness.call("ibkr_approvals_create",json!({"account_id":"DU1234567","preview_id":expired.preview.preview_id.as_uuid().to_string()})).await?;
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .ok_or("text")?
                .contains("expired")
        );
        Ok(())
    }

    #[tokio::test]
    async fn grouped_and_live_dispatch_preserve_explicit_modes_and_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut harness = Harness::new().await?;
        let group = successful_data(
            harness
                .call(
                    "ibkr_bracket_order_preview",
                    json!({"account_id":"DU1234567","symbol":"AAPL","side":"buy","quantity":"1",
            "entry_limit_price":"100","take_profit_limit_price":"110","stop_loss_stop_price":"90"}),
                )
                .await?,
        )?;
        let mut approvals = Vec::new();
        for leg in ["parent", "take_profit", "stop_loss"] {
            approvals.push(
                successful_data(
                    harness
                        .call(
                            "ibkr_approvals_create",
                            json!({"account_id":"DU1234567","preview_id":group[leg]["preview_id"]}),
                        )
                        .await?,
                )?["approval_id"]
                    .clone(),
            );
        }
        let args = json!({"account_id":"DU1234567","parent_approval_id":approvals[0],"take_profit_approval_id":approvals[1],"stop_loss_approval_id":approvals[2],"idempotency_key":"regression-bracket"});
        let mut broker_mode = harness.tools();
        broker_mode.simulate_paper_groups = false;
        assert_eq!(
            execute_tool(&broker_mode, "ibkr_paper_bracket_order_submit", &args)
                .await
                .err()
                .ok_or("native bracket accepted")?
                .code,
            ErrorCode::BrokerCapabilityUnavailable
        );
        harness.paper.enabled = false;
        assert_eq!(
            execute_tool(&harness.tools(), "ibkr_paper_bracket_order_submit", &args)
                .await
                .err()
                .ok_or("disabled paper accepted")?
                .code,
            ErrorCode::PaperTradingDisabled
        );
        harness.paper.enabled = true;
        let mut wrong_account = args.clone();
        wrong_account["account_id"] = json!("DU9999999");
        assert_eq!(
            execute_tool(
                &harness.tools(),
                "ibkr_paper_bracket_order_submit",
                &wrong_account
            )
            .await
            .err()
            .ok_or("unlisted paper account accepted")?
            .code,
            ErrorCode::PaperTradingDisabled
        );
        let submitted = successful_data(
            harness
                .call("ibkr_paper_bracket_order_submit", args)
                .await?,
        )?;
        assert_eq!(
            submitted["broker_order_ids"]
                .as_array()
                .ok_or("legs")?
                .len(),
            3
        );
        // Disabled live config is still consulted after the shared dispatcher has built its policy context.
        let missing = crate::internal::approval::ApprovalId::new()
            .as_uuid()
            .to_string();
        let preview = crate::internal::domain::OrderPreviewId::new()
            .as_uuid()
            .to_string();
        for (name, args) in [
            (
                "ibkr_live_order_submit",
                json!({"account_id":"U1234567","approval_id":missing,"preview_id":preview,"idempotency_key":"missing-live-submit"}),
            ),
            (
                "ibkr_live_order_modify",
                json!({"account_id":"U1234567","approval_id":missing,"preview_id":preview,"broker_order_id":"123","quantity":"1","idempotency_key":"missing-live-modify"}),
            ),
            (
                "ibkr_live_order_cancel",
                json!({"account_id":"U1234567","broker_order_id":"123","idempotency_key":"disabled-live-cancel"}),
            ),
            (
                "ibkr_live_bracket_order_submit",
                json!({"account_id":"U1234567","parent_approval_id":missing,"take_profit_approval_id":missing,"stop_loss_approval_id":missing,"idempotency_key":"missing-live-bracket"}),
            ),
        ] {
            let response = harness.call(name, args).await?;
            assert_eq!(response["result"]["isError"], true, "{name}: {response}");
            let tail = harness
                .audit
                .tail_verified(AuditTailRequest::new(2))
                .await?;
            assert_eq!(tail.events[0].event.tool_name.as_deref(), Some(name));
            assert_ne!(
                tail.events[0].event.result_status,
                AuditResultStatus::Completed
            );
        }
        assert!(harness.audit.pending_live_orders().await?.is_empty());
        assert_eq!(
            execute_tool(&harness.tools(), "synthetic_unregistered_tool", &json!({}))
                .await
                .err()
                .ok_or("unknown dispatch accepted")?
                .code,
            ErrorCode::ReadonlyWriteForbidden
        );
        Ok(())
    }

    #[test]
    fn history_parsing_bounds_filters_and_limits_subtract_only_matching_currency()
    -> Result<(), Box<dyn std::error::Error>> {
        for (status, expected) in [
            ("open", ReadOnlyOrderStatus::Open),
            ("filled", ReadOnlyOrderStatus::Filled),
            ("cancelled", ReadOnlyOrderStatus::Cancelled),
            ("canceled", ReadOnlyOrderStatus::Cancelled),
            ("unknown", ReadOnlyOrderStatus::Unknown),
        ] {
            let request = parse_orders_history_request(
                &json!({"account_id":"DU1234567","status":status,"from":"2026-01-01T00:00:00Z","to":"2026-02-01T00:00:00Z","limit":900}),
            )?;
            assert_eq!(request.status, Some(expected));
            assert_eq!(request.limit, 500);
            assert!(request.from < request.to);
        }
        assert_eq!(
            parse_orders_history_request(&json!({"account_id":"DU1234567","limit":0}))?.limit,
            1
        );
        assert_eq!(
            parse_orders_history_request(&json!({"account_id":"DU1234567"}))?.limit,
            100
        );
        assert!(
            parse_orders_history_request(&json!({"account_id":"DU1234567","status":"invented"}))
                .is_err()
        );
        assert!(
            parse_orders_history_request(&json!({"account_id":"DU1234567","from":"invalid"}))
                .is_err()
        );
        assert!(parse_orders_history_request(&json!({"account_id":""})).is_err());
        assert_eq!(
            parse_contract_id("")
                .err()
                .ok_or("empty contract accepted")?
                .code,
            ErrorCode::InputInvalidContract
        );
        let account = AccountId::from_static("U1234567");
        let mut policy = LiveLimitPolicy::default();
        let empty = build_limits_status(
            account.clone(),
            &policy,
            crate::internal::audit::LiveRateCounts::default(),
        )?;
        assert!(empty.remaining_window_orders.is_none());
        assert!(empty.remaining_session_notional.is_none());
        let usd = CurrencyCode::new("USD").ok_or("USD")?;
        policy.frequency_limit = Some(LiveFrequencyLimit {
            max_orders: 3,
            window_seconds: 60,
        });
        policy.session_limit = Some(LiveSessionLimit {
            reset_daily_utc: false,
            max_orders_per_session: 5,
            max_session_notional: Some(Money {
                amount: Decimal::from(100),
                currency: usd.clone(),
            }),
        });
        let counts = crate::internal::audit::LiveRateCounts {
            submitted_in_window: 10,
            submitted_in_session: 2,
            session_notional: Some(Money {
                amount: Decimal::from(25),
                currency: usd.clone(),
            }),
        };
        let status = build_limits_status(account.clone(), &policy, counts.clone())?;
        assert_eq!(status.remaining_window_orders, Some(0));
        assert_eq!(status.remaining_session_orders, Some(3));
        assert_eq!(
            status.remaining_session_notional.ok_or("remaining")?.amount,
            Decimal::from(75)
        );
        let mut mismatch = counts;
        mismatch
            .session_notional
            .as_mut()
            .ok_or("notional")?
            .currency = CurrencyCode::new("EUR").ok_or("EUR")?;
        assert!(
            build_limits_status(account.clone(), &policy, mismatch)?
                .remaining_session_notional
                .is_none()
        );
        assert_eq!(
            build_limits_status(
                account,
                &policy,
                crate::internal::audit::LiveRateCounts::default()
            )?
            .remaining_session_notional
            .ok_or("full budget")?
            .amount,
            Decimal::from(100)
        );
        Ok(())
    }
    async fn parse_raw_http(raw: Vec<u8>) -> Result<ParsedHttpRequest, GatewayError> {
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(io_error)?;
        let address = listener.local_addr().map_err(io_error)?;
        let client = async {
            let mut stream = TcpStream::connect(address).await.map_err(io_error)?;
            stream.write_all(&raw).await.map_err(io_error)?;
            stream.shutdown().await.map_err(io_error)
        };
        let server = async {
            let (mut stream, _) = listener.accept().await.map_err(io_error)?;
            read_http_request(&mut stream).await
        };
        let (sent, parsed) = tokio::join!(client, server);
        sent?;
        parsed
    }

    #[tokio::test]
    async fn raw_http_parser_rejects_truncated_invalid_and_oversized_frames()
    -> Result<(), Box<dyn std::error::Error>> {
        for (raw, expected) in [
            (Vec::new(), "ended before headers"),
            (b"\r\n\r\n".to_vec(), "line is missing"),
            (b"GET\r\n\r\n".to_vec(), "path is missing"),
            (
                b"GET http://attacker.example/mcp HTTP/1.1\r\n\r\n".to_vec(),
                "line is invalid",
            ),
            (b"GET /mcp HTTP/2.0\r\n\r\n".to_vec(), "line is invalid"),
            (
                b"GET /mcp HTTP/1.1\r\n\xff: abc\r\n\r\n".to_vec(),
                "not UTF-8",
            ),
            (
                b"GET /mcp HTTP/1.1\r\ninvalid-header\r\n\r\n".to_vec(),
                "header is malformed",
            ),
            (
                b"GET /mcp HTTP/1.1\r\n bad: value\r\n\r\n".to_vec(),
                "header is invalid",
            ),
            (
                b"GET /mcp HTTP/1.1\r\nX-Test: value\x01\r\n\r\n".to_vec(),
                "header is invalid",
            ),
            (
                b"POST /mcp HTTP/1.1\r\nContent-Length: +2\r\n\r\n{}".to_vec(),
                "content-length is invalid",
            ),
            (
                b"POST /mcp HTTP/1.1\r\nContent-Length: 999999999999999999999999999999999\r\n\r\n"
                    .to_vec(),
                "content-length is invalid",
            ),
            (
                format!(
                    "POST /mcp HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    MAX_HTTP_BODY_BYTES + 1
                )
                .into_bytes(),
                "body is too large",
            ),
            (
                b"POST /mcp HTTP/1.1\r\nContent-Length: 3\r\n\r\n{}".to_vec(),
                "body ended early",
            ),
            (
                format!(
                    "GET /mcp HTTP/1.1\r\nX-Padding: {}",
                    "x".repeat(MAX_HTTP_HEADER_BYTES)
                )
                .into_bytes(),
                "headers are too large",
            ),
        ] {
            let error = parse_raw_http(raw)
                .await
                .err()
                .ok_or("malformed frame accepted")?;
            assert!(
                error.message.contains(expected),
                "expected {expected}, got {}",
                error.message
            );
        }
        let body = vec![b'a'; 3000];
        let mut raw = format!(
            "POST /mcp?cursor=1 HTTP/1.0\r\nContent-Length: {}\r\nX-Test: value\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(&body);
        let parsed = parse_raw_http(raw).await?;
        assert_eq!(parsed.path, "/mcp");
        assert_eq!(parsed.body, body);
        assert_eq!(parsed.headers["x-test"], "value");
        Ok(())
    }

    #[test]
    fn origins_accept_only_configured_resource_or_the_matching_loopback_port()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = RemoteMcpConfig {
            bind_address: "127.0.0.1:8080".to_string(),
            resource: Some(url::Url::parse("https://gateway.example/mcp")?),
            ..RemoteMcpConfig::default()
        };
        for origin in [
            "https://gateway.example",
            "http://localhost:8080",
            "http://127.0.0.1:8080",
        ] {
            assert!(http_origin_allowed(
                &config,
                &BTreeMap::from([("origin".to_string(), origin.to_string())])
            ));
        }
        for origin in [
            "not-a-url",
            "ftp://localhost:8080",
            "http://alice@localhost:8080",
            "http://alice:password@localhost:8080",
            "http://localhost:8080?secret=1",
            "http://localhost:8080#fragment",
            "http://localhost:8080/not-origin",
        ] {
            assert!(
                !http_origin_allowed(
                    &config,
                    &BTreeMap::from([("origin".to_string(), origin.to_string())])
                ),
                "{origin}"
            );
        }
        let invalid_bind = RemoteMcpConfig {
            bind_address: "not-a-socket".to_string(),
            ..config
        };
        assert!(!http_origin_allowed(
            &invalid_bind,
            &BTreeMap::from([("origin".to_string(), "http://localhost:8080".to_string())])
        ));
        Ok(())
    }

    #[tokio::test]
    async fn http_requests_are_refused_when_their_auth_audit_precondition_fails()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let pool = harness.audit.test_pool();
        sqlx_core::query::query("DROP TABLE audit_events")
            .execute(pool)
            .await?;
        let response=handle_http_request(&harness.http()?,&cached_keys(&harness)?,http_request("/mcp",signed_headers(json!({}))?,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_order_preview","arguments":single_preview_args("DU1234567")}}))?).await;
        assert_eq!(response.status, 503);
        assert_eq!(response_body(&response)?["error"], "AUDIT_WRITE_FAILED");
        let mut runtime = harness.http()?;
        runtime.jwks_url = url::Url::parse("http://unavailable.example/jwks")?;
        let unauthenticated = handle_http_request(
            &runtime,
            &tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default()),
            http_request(
                "/mcp",
                BTreeMap::new(),
                json!({"jsonrpc":"2.0","id":2,"method":"initialize"}),
            )?,
        )
        .await;
        assert_eq!(unauthenticated.status, 503);
        assert_eq!(
            response_body(&unauthenticated)?["error"],
            "AUDIT_WRITE_FAILED"
        );
        let (count,): (i64,) =
            sqlx_core::query_as::query_as("SELECT COUNT(*) FROM order_preview_records")
                .fetch_one(pool)
                .await?;
        assert_eq!(count, 0, "preview executed before auth audit was durable");
        Ok(())
    }

    #[tokio::test]
    async fn stdio_burst_can_use_the_connection_held_by_maintenance()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let runtime = harness.tools();
        let lease = harness.audit.test_pool().acquire().await?;
        let mut burst = Vec::new();
        for id in 1..=8 {
            let frame = json!({"jsonrpc":"2.0", "id":id, "method":"tools/call",
                "params":{"name":"ibkr_health", "arguments":{}}});
            serde_json::to_writer(&mut burst, &frame)?;
            burst.push(b'\n');
        }
        let (mut client, stream) = tokio::io::duplex(burst.len());
        client.write_all(&burst).await?;
        // A full pipe prevents the pending maintenance task from releasing SQLite
        // until the first frame has been read. The call then needs that same lease.
        let maintenance = async move {
            let _ = client.write_all(b"\n").await;
            drop(client);
            drop(lease);
            std::future::pending::<()>().await;
        };
        let mut output = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(3),
            drive_stdio(
                &runtime,
                tokio::io::BufReader::new(stream),
                &mut output,
                maintenance,
            ),
        )
        .await??;

        let responses = serde_json::Deserializer::from_slice(&output)
            .into_iter::<Value>()
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(responses.len(), 8);
        for (index, response) in responses.iter().enumerate() {
            assert_eq!(response["id"], index + 1);
            assert!(response["result"].is_object(), "{response}");
        }
        assert_eq!(
            harness
                .audit
                .tail_verified(AuditTailRequest::new(32))
                .await?
                .events
                .len(),
            16
        );
        Ok(())
    }

    async fn exercise_periodic_tasks(
        backend: &dyn IbkrBackend,
        audit: &SqliteAuditWriter,
        status: AuditResultStatus,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let maintenance = run_periodic_maintenance(backend, audit, Duration::from_secs(5));
        tokio::pin!(maintenance);
        // Poll both interval constructors before moving the virtual clock.
        tokio::select! {
            biased;
            _=&mut maintenance=>return Err("maintenance stopped during initialization".into()),
            _=std::future::ready(())=>{},
        }
        tokio::time::pause();
        tokio::time::advance(BROKER_KEEPALIVE_INTERVAL).await;
        tokio::task::yield_now().await;
        tokio::select! {
            biased;
            _=&mut maintenance=>return Err("maintenance stopped after advancing time".into()),
            _=std::future::ready(())=>{},
        }
        tokio::time::resume();
        let observed = async {
            loop {
                let tail = audit.tail_verified(AuditTailRequest::new(10)).await?;
                if tail.events.iter().any(|row| {
                    row.event.event_type
                        == crate::internal::audit::AuditEventType::BackendSessionChecked
                        && row.event.result_status == status
                }) {
                    break Ok::<(), GatewayError>(());
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            _=&mut maintenance=>return Err("broker failure stopped periodic maintenance".into()),
            result=tokio::time::timeout(Duration::from_secs(2),observed)=> {
                match result {
                    Ok(result)=>result?,
                    Err(error)=> {
                        let tail=audit.tail_verified(AuditTailRequest::new(10)).await?;
                        let states=tail.events.iter().map(|row|(row.event.event_type,row.event.result_status)).collect::<Vec<_>>();
                        return Err(format!("waiting for {status:?}: {error}; events: {states:?}").into());
                    }
                }
            },
        }
        tokio::select! {
            biased;
            _=&mut maintenance=>return Err("maintenance was not left running".into()),
            _=std::future::ready(())=>{},
        }
        Ok(())
    }

    #[tokio::test]
    async fn paused_time_drives_successful_periodic_keepalive_without_real_sleep()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        exercise_periodic_tasks(
            &harness.backend,
            &harness.audit,
            AuditResultStatus::Completed,
        )
        .await
    }

    #[tokio::test]
    async fn paused_time_keeps_periodic_broker_failures_nonfatal()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let missing = FakeBackend::new(FakeFixtureStore::new(
            "/tmp/synthetic-missing-mcp-keepalive-fixture",
        ));
        exercise_periodic_tasks(&missing, &harness.audit, AuditResultStatus::Failed).await
    }
    async fn raw_exchange(
        address: std::net::SocketAddr,
        request: Vec<u8>,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut stream = TcpStream::connect(address).await?;
        stream.write_all(&request).await?;
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response)).await??;
        Ok(response)
    }

    #[tokio::test]
    async fn real_http_wire_authenticates_dispatches_and_returns_empty_notification_responses()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let runtime = harness.http()?;
        let cache = cached_keys(&harness)?;
        let headers = signed_headers(json!({}))?;
        let authorization = headers.get("authorization").ok_or("authorization")?;
        let request_id = RequestId::new();
        let clients = async {
            let body=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_health","arguments":{}}}).to_string();
            let request = format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: {authorization}\r\nOrigin: https://gateway.example\r\nMCP-Protocol-Version: 2025-11-25\r\nX-Request-Id: {}\r\nContent-Length: {}\r\n\r\n{body}",
                request_id.as_uuid(),
                body.len()
            );
            let response = raw_exchange(address, request.into_bytes()).await?;
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200"));
            let boundary = find_header_end(&response).ok_or("HTTP headers")? + 4;
            let payload: Value = serde_json::from_slice(&response[boundary..])?;
            assert_eq!(
                payload["result"]["structuredContent"]["data"]["gateway"],
                "ok"
            );
            let response=raw_exchange(address,format!("POST /mcp HTTP/1.1\r\nAuthorization: Bearer synthetic-invalid-token\r\nContent-Length: {}\r\n\r\n{body}",body.len()).into_bytes()).await?;
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 401"));
            assert!(!String::from_utf8_lossy(&response).contains("synthetic-invalid-token"));
            let body = json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string();
            let response=raw_exchange(address,format!("POST /mcp HTTP/1.1\r\nAuthorization: {authorization}\r\nContent-Length: {}\r\n\r\n{body}",body.len()).into_bytes()).await?;
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 202"));
            assert_eq!(
                response.len(),
                find_header_end(&response).ok_or("headers")? + 4
            );
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            result=serve_http_listener(&runtime,&cache,listener,HttpConnectionTimeouts::default())=>{result?;return Err("HTTP listener exited early".into());}
            result=clients=>result?,
        }
        let events = harness
            .audit
            .tail_verified(AuditTailRequest::new(20))
            .await?;
        let correlated = events
            .events
            .iter()
            .filter(|row| row.event.request_id == request_id)
            .collect::<Vec<_>>();
        assert_eq!(correlated.len(), 3);
        assert!(
            correlated.iter().all(
                |row| row.event.user_id.as_str() == "https://issuer.example/:regression-caller"
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn saturated_listener_refuses_new_clients_and_recovers_its_slot_after_disconnect()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut harness = Harness::new().await?;
        harness.remote.max_connections = 1;
        let runtime = harness.http()?;
        let cache = cached_keys(&harness)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let clients = async {
            let mut held = TcpStream::connect(address).await?;
            held.write_all(b"GET /.well-known/oauth-protected-resource HTTP/1.1\r\n")
                .await?;
            let request = b"GET /.well-known/oauth-protected-resource HTTP/1.1\r\n\r\n".to_vec();
            let mut refused = TcpStream::connect(address).await?;
            let mut response = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), refused.read_to_end(&mut response))
                .await??;
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 503"));
            held.shutdown().await?;
            let mut disconnected = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), held.read_to_end(&mut disconnected))
                .await??;
            assert!(String::from_utf8_lossy(&disconnected).starts_with("HTTP/1.1 400"));
            let recovered = raw_exchange(address, request).await?;
            assert!(
                String::from_utf8_lossy(&recovered).starts_with("HTTP/1.1 200"),
                "disconnected client retained its connection slot"
            );
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            result=serve_http_listener(&runtime,&cache,listener,HttpConnectionTimeouts::default())=>{result?;Err("listener exited during saturation".into())}
            result=clients=>result,
        }
    }

    include!("mcp_sdk_http_tests.rs");
}
