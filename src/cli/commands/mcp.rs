//! MCP serve command.

mod http;
mod tools;

#[cfg(test)]
mod tests;

use crate::cli::output::print_output;
use crate::internal::audit::{AuditResultStatus, SqliteAuditWriter};
use crate::internal::auth::ScopeSet;
use crate::internal::backend::IbkrBackend;
use crate::internal::config::{LiveTradingConfig, RemoteMcpConfig};
use crate::internal::domain::{ErrorCode, GatewayError, LocalUserId, RequestId, SessionId};
use crate::internal::mcp::{
    capabilities::Capabilities, registry, tools::orders_paper::PAPER_ORDER_SIMULATE_TOOL,
};
use crate::internal::orders::LiveOrderWriter;
use http::serve_http;
use serde::Serialize;
use serde_json::{Value, json};
use std::future::Future;
use time::OffsetDateTime;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::time::{Duration, MissedTickBehavior};
use tools::execute_tool;

const MAX_STDIO_FRAME_BYTES: usize = 1024 * 1024;
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";
/// Both transports refresh the existing broker session every minute; authentication remains manual.
const BROKER_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);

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

fn invalid_mcp_request(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Send a valid MCP tools/call request".to_string()),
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
