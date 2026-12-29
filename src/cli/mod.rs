//! Operator CLI library for tests and the `ibkr-agent` binary.

pub mod audit;
pub mod commands;
mod doctor;
mod init;
pub mod output;
mod profile;
pub mod runtime;
mod secret_file;

use crate::cli::runtime::CliRuntime;
use crate::internal::audit::{AuditEventType, AuditResultStatus};
use crate::internal::auth::{
    ACCOUNTS_READ, AUDIT_READ, HEALTH_READ, MARKETDATA_READ, ORDERS_LIVE_CANCEL,
    ORDERS_LIVE_MODIFY, ORDERS_LIVE_SUBMIT, ORDERS_PAPER_CANCEL, ORDERS_PAPER_SUBMIT,
    ORDERS_PREVIEW, ORDERS_READ, PORTFOLIO_READ, POSITIONS_READ,
};
use crate::internal::domain::{ErrorCode, GatewayError};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// IBKR Agent Gateway operator CLI.
#[derive(Debug, Parser)]
#[command(name = "ibkr-agent")]
#[command(about = "Local IBKR Agent Gateway CLI")]
pub struct Cli {
    /// Optional config path. Doctor looks for ~/.ibkr-agent/gateway.json. Other commands default to the demo.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Emit JSON output.
    #[arg(long, global = true)]
    pub json: bool,
    /// Optional request id for future correlation.
    #[arg(long, global = true)]
    pub request_id: Option<String>,
    /// Command to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Order writer selected independently for paper and live operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum OrderBrokerChoice {
    /// Simulate writes locally without sending orders to the broker.
    LocalCandidate,
    /// Use the configured Client Portal Gateway writer.
    ClientPortal,
    /// Refuse all writes.
    Refusing,
}

pub use OrderBrokerChoice as LiveBrokerChoice;
pub use OrderBrokerChoice as PaperBrokerChoice;

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a private profile and MCP client settings without contacting a broker.
    Init(init::InitOptions),
    /// Offline full-state backup and restoration; no broker backend is started.
    State {
        #[command(subcommand)]
        command: StateCommand,
    },
    /// Diagnose a deployed OAuth MCP endpoint using a dedicated health-only token.
    CompatProbe {
        /// Canonical public HTTPS MCP resource URL.
        #[arg(long)]
        endpoint: String,
        /// Expected OAuth issuer URL; never discovered from untrusted input.
        #[arg(long)]
        issuer: String,
        /// Environment variable containing a dedicated health-only OAuth token.
        #[arg(long)]
        token_env: String,
    },
    /// Check the configuration, audit chain, broker session and MCP access without placing orders.
    Doctor,
    /// Gateway health.
    Health,
    /// Broker backend commands.
    Backend {
        /// Backend subcommand.
        #[command(subcommand)]
        command: BackendCommand,
    },
    /// Broker session commands.
    Session {
        /// Session subcommand.
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Account commands.
    Account {
        /// Account subcommand.
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// Accounts commands.
    Accounts {
        /// Accounts subcommand.
        #[command(subcommand)]
        command: AccountsCommand,
    },
    /// Approval commands.
    Approvals {
        /// Approval subcommand.
        #[command(subcommand)]
        command: ApprovalsCommand,
    },
    /// Portfolio commands.
    Portfolio {
        /// Portfolio subcommand.
        #[command(subcommand)]
        command: PortfolioCommand,
    },
    /// Positions commands.
    Positions {
        /// Positions subcommand.
        #[command(subcommand)]
        command: PositionsCommand,
    },
    /// Contract commands.
    Contracts {
        /// Contract subcommand.
        #[command(subcommand)]
        command: ContractsCommand,
    },
    /// Market data commands.
    Market {
        /// Market subcommand.
        #[command(subcommand)]
        command: MarketCommand,
    },
    /// Order and trading workflow commands.
    Orders {
        /// Orders subcommand.
        #[command(subcommand)]
        command: OrdersCommand,
    },
    /// Execution read-only commands.
    Executions {
        /// Executions subcommand.
        #[command(subcommand)]
        command: ExecutionsCommand,
    },
    /// Audit commands.
    Audit {
        /// Audit subcommand.
        #[command(subcommand)]
        command: AuditCommand,
    },
    /// Durable live kill switch shared with running gateway processes.
    KillSwitch {
        /// Operator action.
        #[command(subcommand)]
        command: KillSwitchCommand,
    },
    /// MCP commands.
    Mcp {
        /// MCP subcommand.
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Sidecar relay commands.
    Sidecar {
        /// Sidecar subcommand.
        #[command(subcommand)]
        command: SidecarCommand,
    },
}

/// Operator actions on the durable live gate.
#[derive(Debug, Subcommand)]
pub enum KillSwitchCommand {
    /// Inspect the persisted gate.
    Status,
    /// Permit future live writes after all other gates pass.
    Open {
        #[arg(long)]
        reason: String,
    },
    /// Refuse future live writes immediately.
    Close {
        #[arg(long)]
        reason: String,
    },
}

/// Backend commands.
#[derive(Debug, Subcommand)]
pub enum BackendCommand {
    /// Show backend status.
    Status,
}

/// Session commands.
#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Show safe manual session requirements.
    Requirements,
}

/// Account commands.
#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    /// Show account summary.
    Summary {
        /// Account id.
        #[arg(long)]
        account: String,
    },
}

/// Accounts commands.
#[derive(Debug, Subcommand)]
pub enum AccountsCommand {
    /// List accessible accounts.
    List,
}

/// Approval commands.
#[derive(Debug, Subcommand)]
pub enum ApprovalsCommand {
    /// Create an approval. Defaults to paper only.
    Create {
        /// Account id.
        #[arg(long)]
        account: String,
        /// Preview id returned by `orders preview`.
        #[arg(long)]
        preview_id: String,
        /// Approve one new live order.
        #[arg(long,conflicts_with_all=["live_modify","live_bracket"])]
        live_submit: bool,
        /// Approve a replacement for this live broker order ID.
        #[arg(long, conflicts_with = "live_bracket")]
        live_modify: Option<String>,
        /// Approve this leg of a live bracket.
        #[arg(long)]
        live_bracket: bool,
        /// Approval TTL in seconds.
        #[arg(long, default_value_t = 300)]
        ttl_seconds: i64,
    },
}

/// Portfolio commands.
#[derive(Debug, Subcommand)]
pub enum PortfolioCommand {
    /// Show portfolio snapshot.
    Snapshot {
        /// Account id.
        #[arg(long)]
        account: String,
    },
}

/// Positions commands.
#[derive(Debug, Subcommand)]
pub enum PositionsCommand {
    /// List positions.
    List {
        /// Account id.
        #[arg(long)]
        account: String,
    },
}

/// Contract commands.
#[derive(Debug, Subcommand)]
pub enum ContractsCommand {
    /// Search contracts.
    Search {
        /// Query text.
        query: String,
        /// Filter stock or ETF candidates.
        #[arg(long, value_parser = commands::contracts::parse_asset_class)]
        asset_class: Option<crate::internal::domain::AssetClass>,
        /// Filter the trading currency (case insensitive).
        #[arg(long, value_parser = commands::contracts::parse_currency)]
        currency: Option<crate::internal::domain::CurrencyCode>,
        /// Filter the exchange or route (case insensitive).
        #[arg(long, value_parser = commands::contracts::parse_exchange)]
        exchange: Option<String>,
    },
    /// Resolve a contract.
    Resolve {
        /// Symbol or query.
        query: String,
        /// Filter stock or ETF candidates.
        #[arg(long, value_parser = commands::contracts::parse_asset_class)]
        asset_class: Option<crate::internal::domain::AssetClass>,
        /// Filter the trading currency (case insensitive).
        #[arg(long, value_parser = commands::contracts::parse_currency)]
        currency: Option<crate::internal::domain::CurrencyCode>,
        /// Filter the exchange or route (case insensitive).
        #[arg(long, value_parser = commands::contracts::parse_exchange)]
        exchange: Option<String>,
    },
}

/// Market data commands.
#[derive(Debug, Subcommand)]
pub enum MarketCommand {
    /// Show market snapshot.
    Snapshot {
        /// Contract id.
        #[arg(long)]
        contract_id: String,
    },
    /// Show historical bars.
    Bars {
        /// Contract id.
        #[arg(long)]
        contract_id: String,
        /// Duration.
        #[arg(long)]
        duration: String,
        /// Bar size.
        #[arg(long)]
        bar_size: String,
    },
}

/// Orders commands.
#[derive(Debug, Subcommand)]
pub enum OrdersCommand {
    /// List read-only orders.
    List {
        /// Account id.
        #[arg(long)]
        account: String,
    },
    /// Read order status.
    Status {
        /// Account id.
        #[arg(long)]
        account: String,
        /// Broker order id.
        #[arg(long)]
        broker_order_id: String,
    },
    /// Create a non-executable order preview.
    Preview {
        /// Account id.
        #[arg(long)]
        account: String,
        /// Symbol.
        #[arg(long)]
        symbol: String,
        /// Side.
        #[arg(long)]
        side: String,
        /// Quantity.
        #[arg(long)]
        quantity: String,
        /// Limit price.
        #[arg(long)]
        limit_price: String,
        /// Currency.
        #[arg(long, default_value = "USD")]
        currency: String,
        /// Broker time in force after submission. Preview expiry is unchanged.
        #[arg(long, default_value = "day", value_parser = ["day", "gtc"])]
        time_in_force: String,
        /// Explicitly enable preview for this local command.
        #[arg(long, default_value_t = false)]
        enable_preview: bool,
    },
    /// Submit a paper order candidate when explicitly enabled.
    Submit {
        /// Account id.
        #[arg(long)]
        account: Option<String>,
        /// Approval id returned by `approvals create`.
        #[arg(long)]
        approval_id: Option<String>,
        /// Idempotency key.
        #[arg(long)]
        idempotency_key: Option<String>,
        /// Explicitly enable paper submit.
        #[arg(long, default_value_t = false)]
        enable_paper: bool,
        /// Paper writer. Defaults to local-candidate for fake and refusing otherwise.
        #[arg(long, value_enum)]
        paper_broker: Option<PaperBrokerChoice>,
    },
    /// Cancel a paper order candidate when explicitly enabled.
    Cancel {
        /// Account id.
        #[arg(long)]
        account: Option<String>,
        /// Broker order id.
        #[arg(long)]
        broker_order_id: Option<String>,
        /// Idempotency key.
        #[arg(long)]
        idempotency_key: Option<String>,
        /// Explicitly enable paper cancel.
        #[arg(long, default_value_t = false)]
        enable_paper: bool,
        /// Paper writer. Defaults to local-candidate for fake and refusing otherwise.
        #[arg(long, value_enum)]
        paper_broker: Option<PaperBrokerChoice>,
    },
    /// Live order submit gated by explicit live flags.
    LiveSubmit {
        /// Account id.
        #[arg(long)]
        account: String,
        /// Approval id returned by `approvals create`.
        #[arg(long)]
        approval_id: String,
        /// Idempotency key.
        #[arg(long)]
        idempotency_key: String,
        /// Explicitly enable live submit.
        #[arg(long, default_value_t = false)]
        enable_live: bool,
        /// Simulate the required live submit scope.
        #[arg(long, default_value_t = false)]
        live_scope: bool,
        /// Deprecated: use kill-switch open --reason before this command.
        #[arg(long, default_value_t = false)]
        open_kill_switch: bool,
        /// Acknowledge the paper-to-live checklist.
        #[arg(long, default_value_t = false)]
        acknowledge_paper_to_live: bool,
        /// Live writer. Defaults to local-candidate for fake and refusing otherwise.
        #[arg(long, value_enum)]
        live_broker: Option<LiveBrokerChoice>,
    },
    /// Live order cancel gated by explicit live flags.
    LiveCancel {
        /// Account id.
        #[arg(long)]
        account: String,
        /// Broker order id.
        #[arg(long)]
        broker_order_id: String,
        /// Idempotency key.
        #[arg(long)]
        idempotency_key: String,
        /// Explicitly enable live cancel.
        #[arg(long, default_value_t = false)]
        enable_live: bool,
        /// Simulate the required live cancel scope.
        #[arg(long, default_value_t = false)]
        live_scope: bool,
        /// Deprecated: use kill-switch open --reason before this command.
        #[arg(long, default_value_t = false)]
        open_kill_switch: bool,
        /// Acknowledge the paper-to-live checklist.
        #[arg(long, default_value_t = false)]
        acknowledge_paper_to_live: bool,
        /// Live writer. Defaults to local-candidate for fake and refusing otherwise.
        #[arg(long, value_enum)]
        live_broker: Option<LiveBrokerChoice>,
    },
    /// Forbidden order modify.
    Modify,
    /// Forbidden order approve.
    Approve,
}

/// Executions commands.
#[derive(Debug, Subcommand)]
pub enum ExecutionsCommand {
    /// List executions.
    List {
        /// Account id.
        #[arg(long)]
        account: String,
        /// Optional from timestamp.
        #[arg(long)]
        from: Option<String>,
    },
}

/// Offline runtime maintenance commands using explicit files and a key reference.
#[derive(Debug, Subcommand)]
pub enum StateCommand {
    /// Back up an existing complete workflow database without overwriting files.
    Backup {
        #[arg(long)]
        database: std::path::PathBuf,
        #[arg(long)]
        output: std::path::PathBuf,
        #[command(flatten)]
        key: StateKey,
    },
    /// Resolve a live submit or modify independently verified as never applied.
    ResolveLive {
        #[arg(long)]
        database: PathBuf,
        #[arg(long)]
        account: String,
        #[arg(long)]
        idempotency_key: String,
        /// External incident or broker evidence reference (stored as a digest).
        #[arg(long)]
        evidence_reference: String,
        /// Attest all writers are stopped and the broker confirmed no effect.
        #[arg(long, required = true)]
        confirm_not_applied: bool,
        #[command(flatten)]
        key: StateKey,
    },
    /// Restore an authenticated backup to a new, write-quarantined database.
    Restore {
        #[arg(long)]
        input: std::path::PathBuf,
        #[arg(long)]
        output: std::path::PathBuf,
        #[command(flatten)]
        key: StateKey,
    },
}

/// Original audit key source for an offline snapshot.
#[derive(Debug, clap::Args)]
#[group(required = true, multiple = false)]
pub struct StateKey {
    #[arg(long)]
    hmac_secret_env: Option<String>,
    #[arg(long)]
    hmac_secret_file: Option<PathBuf>,
}

/// Audit commands.
#[derive(Debug, Subcommand)]
pub enum AuditCommand {
    /// Tail recent audit events.
    Tail {
        /// Check only the returned records and their links, skipping earlier history.
        #[arg(long, conflicts_with = "database_url")]
        recent_only: bool,
        /// Maximum number of events.
        #[arg(long, default_value_t = 100)]
        limit: u32,
        /// SQLite database URL.
        #[arg(long, default_value = "")]
        database_url: String,
    },
    /// Export recent audit events as redacted JSONL.
    Export {
        /// Maximum number of events.
        #[arg(long, default_value_t = 500)]
        limit: u32,
        /// SQLite database URL.
        #[arg(long, default_value = "")]
        database_url: String,
    },
    /// Verify the full audit HMAC chain.
    Verify {
        /// SQLite database URL.
        #[arg(long, default_value = "")]
        database_url: String,
        /// Environment variable containing the audit HMAC key for external DBs.
        #[arg(long, default_value = "")]
        hmac_secret_env: String,
    },
}

/// MCP commands.
#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Serve MCP locally.
    Serve {
        /// Transport.
        #[arg(long)]
        transport: String,
        /// Describe the selected MCP transport and exit without serving.
        #[arg(long, default_value_t = false)]
        describe: bool,
        /// Add a one-step paper simulation tool to an explicitly configured fake stdio profile.
        #[arg(long)]
        enable_paper_simulation: bool,
        /// Explicitly enable remote MCP HTTP for this invocation.
        #[arg(long, default_value_t = false)]
        enable_remote_mcp: bool,
        /// HTTP bind address for remote MCP.
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
        /// Live writer. Defaults to local-candidate for fake and refusing otherwise.
        #[arg(long, value_enum)]
        live_broker: Option<LiveBrokerChoice>,
        /// Paper writer. Defaults to local-candidate for fake and refusing otherwise.
        #[arg(long, value_enum)]
        paper_broker: Option<PaperBrokerChoice>,
        /// Deprecated. Use the authorized kill-switch open command before startup.
        #[arg(long, default_value_t = false)]
        open_live_kill_switch: bool,
    },
}

/// Sidecar commands.
#[derive(Debug, Subcommand)]
pub enum SidecarCommand {
    /// Run the private remote relay service behind HTTPS termination.
    Serve {
        /// Explicit relay settings file.
        #[arg(long)]
        settings: std::path::PathBuf,
    },
    /// Run the local outbound-only sidecar daemon.
    Run {
        /// Explicit daemon settings file.
        #[arg(long)]
        settings: std::path::PathBuf,
    },
    /// Revoke the configured pairing durably, including on running relays.
    Revoke {
        /// Explicit relay settings file.
        #[arg(long)]
        settings: std::path::PathBuf,
    },
    /// Simulate sidecar identities locally.
    #[command(hide = true)]
    Identity {
        /// Identity subcommand.
        #[command(subcommand)]
        command: SidecarIdentityCommand,
    },
    /// Preview pairing records locally. Use sidecar revoke for active pairings.
    #[command(hide = true)]
    Pairing {
        /// Pairing subcommand.
        #[command(subcommand)]
        command: SidecarPairingCommand,
    },
    /// Simulate sidecar sessions locally.
    #[command(hide = true)]
    Session {
        /// Session subcommand.
        #[command(subcommand)]
        command: SidecarSessionCommand,
    },
    /// Validate simulated relay requests locally.
    #[command(hide = true)]
    Relay {
        /// Relay subcommand.
        #[command(subcommand)]
        command: SidecarRelayCommand,
    },
}

/// Sidecar identity commands.
#[derive(Debug, Subcommand)]
pub enum SidecarIdentityCommand {
    /// Simulate a sidecar identity without registering it.
    Create {
        /// Display name.
        #[arg(long)]
        display_name: Option<String>,
        /// Public key or public key fingerprint.
        #[arg(long)]
        public_key: String,
    },
}

/// Sidecar pairing commands.
#[derive(Debug, Subcommand)]
pub enum SidecarPairingCommand {
    /// Simulate a pairing record without binding a relay.
    Create {
        /// Remote gateway instance id.
        #[arg(long)]
        remote_instance_id: String,
        /// Sidecar id.
        #[arg(long)]
        sidecar_id: String,
        /// User id.
        #[arg(long)]
        user_id: String,
        /// Pairing TTL in seconds.
        #[arg(long, default_value_t = 300)]
        ttl_seconds: i64,
    },
    /// Unsupported. Use sidecar revoke --settings <RELAY_SETTINGS> on the relay host.
    Revoke {
        /// Pairing id.
        #[arg(long)]
        pairing_id: String,
    },
}

/// Sidecar relay session commands.
#[derive(Debug, Subcommand)]
pub enum SidecarSessionCommand {
    /// Simulate session data without connecting to a relay.
    Create {
        /// Remote gateway instance id.
        #[arg(long)]
        remote_instance_id: String,
        /// Sidecar id.
        #[arg(long)]
        sidecar_id: String,
        /// Session TTL in seconds.
        #[arg(long, default_value_t = 300)]
        ttl_seconds: i64,
    },
}

/// Sidecar relay commands.
#[derive(Debug, Subcommand)]
pub enum SidecarRelayCommand {
    /// Simulate request validation without forwarding the request.
    Accept {
        /// Remote gateway instance id.
        #[arg(long)]
        remote_instance_id: String,
        /// Sidecar id.
        #[arg(long)]
        sidecar_id: String,
        /// Session TTL in seconds for this local acceptance check.
        #[arg(long, default_value_t = 300)]
        ttl_seconds: i64,
        /// MCP tool name.
        #[arg(long)]
        tool_name: String,
        /// Required gateway scope.
        #[arg(long)]
        scope: String,
        /// Safe JSON payload to hash for forwarding.
        #[arg(long, default_value = "{}")]
        payload_json: String,
    },
}

/// Parses command line args and runs the CLI.
pub async fn run_from_args(
    args: impl IntoIterator<Item = impl Into<std::ffi::OsString> + Clone>,
) -> Result<(), crate::internal::domain::GatewayError> {
    let cli = Cli::parse_from(args);
    run(cli).await
}

/// Runs the parsed CLI.
pub async fn run(cli: Cli) -> Result<(), crate::internal::domain::GatewayError> {
    if let Command::Init(options) = cli.command {
        if cli.config.is_some() {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Use --directory to initialize a new profile without --config",
                false,
                None,
            ));
        }
        return init::run(options, cli.json);
    }
    if let Command::State { command } = &cli.command {
        if cli.config.is_some() {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "State maintenance uses explicit files and does not accept --config",
                false,
                None,
            ));
        }
        return commands::state::run(command, cli.json).await;
    }
    if let Command::CompatProbe {
        endpoint,
        issuer,
        token_env,
    } = &cli.command
    {
        return commands::compat::run(endpoint, issuer, token_env, cli.json).await;
    }
    if let Command::Sidecar { command } = &cli.command
        && let Some(result) = commands::sidecar::network_command(command).await
    {
        return result;
    }
    let selected = match (&cli.command, &cli.config) {
        (Command::Doctor, None) => profile::installed_config()?,
        _ => cli.config.clone(),
    };
    let mut runtime = CliRuntime::load(selected.as_deref()).await?;
    if selected.is_none() && matches!(cli.command, Command::Mcp { .. } | Command::Doctor) {
        // Standalone CLI smoke commands keep their existing simulated workflows.
        runtime.scopes = profile::Profile::ReadOnly.scopes(false, false)?;
    }
    let audit_metadata = command_audit_metadata(&cli.command);
    let result = if let Some(metadata) = audit_metadata
        && !runtime.scopes.contains(metadata.scope)
    {
        Err(GatewayError::new(
            ErrorCode::AuthMissingScope,
            format!("Missing required scope: {}", metadata.scope),
            false,
            Some("Enable the required local scope in config".to_string()),
        ))
    } else {
        execute_command(&cli, &runtime).await
    };

    if let Some(metadata) = audit_metadata {
        let id = record_command_audit(&runtime, &metadata, &result).await?;
        return result.map_err(|error| error.with_audit_event_id(id));
    }
    result
}

// Keep early returns and `?` inside the command's audit boundary.
async fn execute_command(cli: &Cli, runtime: &CliRuntime) -> Result<(), GatewayError> {
    // MCP performs recovery only when starting a server, after checking transport flags.
    if !matches!(
        cli.command,
        Command::KillSwitch { .. }
            | Command::Doctor
            | Command::Mcp { .. }
            | Command::Sidecar { .. }
            | Command::Audit {
                command: AuditCommand::Tail {
                    recent_only: true,
                    ..
                }
            }
    ) {
        runtime::recover_orders(&runtime.audit_writer, runtime.backend.as_ref()).await?;
    }
    match &cli.command {
        Command::Init(_) | Command::State { .. } | Command::CompatProbe { .. } => {
            Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Standalone commands must run before broker startup",
                false,
                None,
            ))
        }
        Command::Doctor => doctor::run(runtime, cli.json).await,
        Command::Health => commands::health::run(cli.json),
        Command::KillSwitch { command } => {
            commands::kill_switch::run(
                &runtime.audit_writer,
                command,
                runtime.live_trading_config.enabled,
                cli.json,
            )
            .await
        }
        Command::Backend {
            command: BackendCommand::Status,
        } => commands::backend::status(runtime.backend.as_ref(), cli.json).await,
        Command::Session {
            command: SessionCommand::Requirements,
        } => commands::backend::requirements(runtime.backend.as_ref(), cli.json).await,
        Command::Accounts {
            command: AccountsCommand::List,
        } => commands::accounts::list(runtime.backend.as_ref(), cli.json).await,
        Command::Approvals {
            command:
                ApprovalsCommand::Create {
                    account,
                    preview_id,
                    ttl_seconds,
                    live_submit,
                    live_modify,
                    live_bracket,
                },
        } => {
            use crate::internal::approval::ApprovalPurpose;
            let purpose = if let Some(id) = live_modify {
                ApprovalPurpose::LiveModify(
                    crate::internal::domain::BrokerOrderId::new(id.clone()).ok_or_else(|| {
                        GatewayError::new(
                            ErrorCode::OrderValidationFailed,
                            "Invalid broker order ID",
                            false,
                            None,
                        )
                    })?,
                )
            } else if *live_submit {
                ApprovalPurpose::LiveSubmit
            } else if *live_bracket {
                ApprovalPurpose::LiveBracket
            } else {
                ApprovalPurpose::Paper
            };
            if purpose != ApprovalPurpose::Paper
                && (!runtime.live_trading_config.enabled
                    || !runtime
                        .live_trading_config
                        .allowed_accounts
                        .iter()
                        .any(|a| a.as_str() == account))
            {
                return Err(GatewayError::new(
                    ErrorCode::LiveTradingDisabled,
                    "Live approval requires an enabled allowlisted account",
                    false,
                    None,
                ));
            }
            commands::approvals::create_for(
                &runtime.audit_writer,
                account,
                preview_id,
                *ttl_seconds,
                purpose,
                cli.json,
            )
            .await
        }
        Command::Account {
            command: AccountCommand::Summary { account },
        } => commands::account::summary(runtime.backend.as_ref(), account, cli.json).await,
        Command::Portfolio {
            command: PortfolioCommand::Snapshot { account },
        } => {
            commands::portfolio::snapshot(
                runtime.backend.as_ref(),
                account,
                &runtime.scopes,
                cli.json,
            )
            .await
        }
        Command::Positions {
            command: PositionsCommand::List { account },
        } => commands::positions::list(runtime.backend.as_ref(), account, cli.json).await,
        Command::Contracts {
            command:
                ContractsCommand::Search {
                    query,
                    asset_class,
                    currency,
                    exchange,
                },
        } => {
            commands::contracts::search(
                runtime.backend.as_ref(),
                query,
                commands::contracts::ContractFilters {
                    asset_class: *asset_class,
                    currency: currency.as_ref(),
                    exchange: exchange.as_deref(),
                },
                cli.json,
            )
            .await
        }
        Command::Contracts {
            command:
                ContractsCommand::Resolve {
                    query,
                    asset_class,
                    currency,
                    exchange,
                },
        } => {
            commands::contracts::resolve(
                runtime.backend.as_ref(),
                query,
                commands::contracts::ContractFilters {
                    asset_class: *asset_class,
                    currency: currency.as_ref(),
                    exchange: exchange.as_deref(),
                },
                cli.json,
            )
            .await
        }
        Command::Market {
            command: MarketCommand::Snapshot { contract_id },
        } => commands::market::snapshot(runtime.backend.as_ref(), contract_id, cli.json).await,
        Command::Market {
            command:
                MarketCommand::Bars {
                    contract_id,
                    duration,
                    bar_size,
                },
        } => {
            commands::market::bars(
                runtime.backend.as_ref(),
                contract_id,
                duration,
                bar_size,
                cli.json,
            )
            .await
        }
        Command::Orders {
            command: OrdersCommand::List { account },
        } => commands::orders::list(runtime.backend.as_ref(), account, cli.json).await,
        Command::Orders {
            command:
                OrdersCommand::Status {
                    account,
                    broker_order_id,
                },
        } => {
            commands::orders::status(runtime.backend.as_ref(), account, broker_order_id, cli.json)
                .await
        }
        Command::Orders {
            command:
                OrdersCommand::Preview {
                    account,
                    symbol,
                    side,
                    quantity,
                    limit_price,
                    currency,
                    time_in_force,
                    enable_preview,
                },
        } => {
            commands::orders_preview::preview(
                &runtime.audit_writer,
                runtime.backend.as_ref(),
                commands::orders_preview::PreviewRequest {
                    account,
                    symbol,
                    side,
                    quantity,
                    limit_price,
                    currency,
                    time_in_force,
                    enable_preview: *enable_preview,
                },
                cli.json,
            )
            .await
        }
        Command::Orders {
            command:
                OrdersCommand::Submit {
                    account,
                    approval_id,
                    idempotency_key,
                    enable_paper,
                    paper_broker,
                },
        } => match (
            account.as_deref(),
            approval_id.as_deref(),
            idempotency_key.as_deref(),
        ) {
            (Some(account), Some(approval_id), Some(idempotency_key)) => {
                let writer = runtime.paper_order_writer(runtime.writer_choice(*paper_broker))?;
                commands::orders_paper::submit_with_runtime(
                    commands::orders_paper::PaperOrderCommandRuntime {
                        audit_writer: &runtime.audit_writer,
                        writer: writer.as_ref(),
                        config: &runtime.paper_trading_config,
                    },
                    account,
                    approval_id,
                    idempotency_key,
                    *enable_paper,
                    cli.json,
                )
                .await
            }
            (_, None, _) => Err(GatewayError::new(
                ErrorCode::PaperApprovalRequired,
                "Paper submit requires an approval id",
                false,
                Some("Run `ibkr-agent approvals create` and pass --approval-id".to_string()),
            )),
            _ => commands::orders::refuse_write("submit"),
        },
        Command::Orders {
            command:
                OrdersCommand::Cancel {
                    account,
                    broker_order_id,
                    idempotency_key,
                    enable_paper,
                    paper_broker,
                },
        } => match (
            account.as_deref(),
            broker_order_id.as_deref(),
            idempotency_key.as_deref(),
        ) {
            (Some(account), Some(broker_order_id), Some(idempotency_key)) => {
                let writer = runtime.paper_order_writer(runtime.writer_choice(*paper_broker))?;
                commands::orders_paper::cancel_with_runtime(
                    commands::orders_paper::PaperOrderCommandRuntime {
                        audit_writer: &runtime.audit_writer,
                        writer: writer.as_ref(),
                        config: &runtime.paper_trading_config,
                    },
                    account,
                    broker_order_id,
                    idempotency_key,
                    *enable_paper,
                    cli.json,
                )
                .await
            }
            _ => commands::orders::refuse_write("cancel"),
        },
        Command::Orders {
            command:
                OrdersCommand::LiveSubmit {
                    account,
                    approval_id,
                    idempotency_key,
                    enable_live,
                    live_scope,
                    open_kill_switch,
                    acknowledge_paper_to_live,
                    live_broker,
                },
        } => {
            let writer = runtime.live_order_writer(runtime.writer_choice(*live_broker))?;
            commands::orders_live::submit(
                commands::orders_live::LiveOrderCommandRuntime {
                    audit_writer: &runtime.audit_writer,
                    backend: runtime.backend.as_ref(),
                    writer: writer.as_ref(),
                    live_config: &runtime.live_trading_config,
                    live_policy: runtime.live_limit_policy.as_ref(),
                },
                account,
                approval_id,
                idempotency_key,
                commands::orders_live::LiveCommandGates {
                    enable_live: *enable_live,
                    live_scope: *live_scope,
                    open_kill_switch: *open_kill_switch,
                    acknowledge_migration: *acknowledge_paper_to_live,
                },
                cli.json,
            )
            .await
        }
        Command::Orders {
            command:
                OrdersCommand::LiveCancel {
                    account,
                    broker_order_id,
                    idempotency_key,
                    enable_live,
                    live_scope,
                    open_kill_switch,
                    acknowledge_paper_to_live,
                    live_broker,
                },
        } => {
            let writer = runtime.live_order_writer(runtime.writer_choice(*live_broker))?;
            commands::orders_live::cancel(
                commands::orders_live::LiveOrderCommandRuntime {
                    audit_writer: &runtime.audit_writer,
                    backend: runtime.backend.as_ref(),
                    writer: writer.as_ref(),
                    live_config: &runtime.live_trading_config,
                    live_policy: runtime.live_limit_policy.as_ref(),
                },
                account,
                broker_order_id,
                idempotency_key,
                commands::orders_live::LiveCommandGates {
                    enable_live: *enable_live,
                    live_scope: *live_scope,
                    open_kill_switch: *open_kill_switch,
                    acknowledge_migration: *acknowledge_paper_to_live,
                },
                cli.json,
            )
            .await
        }
        Command::Orders {
            command: OrdersCommand::Modify,
        } => commands::orders::refuse_write("modify"),
        Command::Orders {
            command: OrdersCommand::Approve,
        } => commands::orders::refuse_write("approve"),
        Command::Executions {
            command: ExecutionsCommand::List { account, from: _ },
        } => commands::orders::executions(runtime.backend.as_ref(), account, cli.json).await,
        Command::Audit {
            command:
                AuditCommand::Tail {
                    limit,
                    database_url,
                    recent_only,
                },
        } => {
            if *recent_only {
                commands::audit::tail_recent(&runtime.audit_writer, *limit, cli.json).await
            } else {
                commands::audit::tail(&runtime.audit_writer, database_url, *limit, cli.json).await
            }
        }
        Command::Audit {
            command:
                AuditCommand::Export {
                    limit,
                    database_url,
                },
        } => commands::audit::export(&runtime.audit_writer, database_url, *limit, cli.json).await,
        Command::Audit {
            command:
                AuditCommand::Verify {
                    database_url,
                    hmac_secret_env,
                },
        } => {
            commands::audit::verify(
                &runtime.audit_writer,
                database_url,
                hmac_secret_env,
                cli.json,
            )
            .await
        }
        Command::Mcp {
            command:
                McpCommand::Serve {
                    transport,
                    describe,
                    enable_remote_mcp,
                    enable_paper_simulation,
                    bind,
                    live_broker,
                    paper_broker,
                    open_live_kill_switch,
                },
        } => {
            let live_broker = runtime.writer_choice(*live_broker);
            let paper_broker = runtime.writer_choice(*paper_broker);
            if *enable_paper_simulation
                && (cli.config.is_none()
                    || runtime.backend_kind != crate::internal::domain::BrokerBackendKind::Fake
                    || transport != "stdio"
                    || *enable_remote_mcp
                    || paper_broker != PaperBrokerChoice::LocalCandidate
                    || live_broker != LiveBrokerChoice::LocalCandidate
                    || !runtime.paper_trading_config.enabled
                    || !runtime.scopes.contains(ORDERS_PREVIEW)
                    || !runtime.scopes.contains(ORDERS_PAPER_SUBMIT))
            {
                return Err(GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Paper simulation requires an explicit fake stdio profile and local candidate writers",
                    false,
                    Some("Use the profile generated by init --profile paper --backend fake".into()),
                ));
            }
            let live_writer = runtime.live_order_writer(live_broker)?;
            let paper_writer = runtime.paper_order_writer(paper_broker)?;
            commands::mcp::serve(
                runtime.backend.as_ref(),
                &runtime.audit_writer,
                &runtime.scopes,
                &runtime.live_trading_config,
                live_writer.as_ref(),
                commands::mcp::McpServeOptions {
                    transport,
                    describe: *describe,
                    enable_remote_mcp: *enable_remote_mcp,
                    enable_paper_simulation: *enable_paper_simulation,
                    bind,
                    remote_mcp_config: &runtime.remote_mcp_config,
                    json: cli.json,
                    live_reconciler_interval_seconds: runtime.live_reconciler_interval_seconds,
                    open_live_kill_switch: *open_live_kill_switch,
                    live_limit_policy: runtime.live_limit_policy.as_ref(),
                    paper_writer: paper_writer.as_ref(),
                    paper_trading_config: &runtime.paper_trading_config,
                    simulate_paper_groups: paper_broker == PaperBrokerChoice::LocalCandidate,
                },
            )
            .await
        }
        Command::Sidecar {
            command:
                SidecarCommand::Serve { .. }
                | SidecarCommand::Run { .. }
                | SidecarCommand::Revoke { .. },
        } => Err(crate::internal::sidecar::network::config::configuration_error()),
        Command::Sidecar {
            command:
                SidecarCommand::Identity {
                    command:
                        SidecarIdentityCommand::Create {
                            display_name,
                            public_key,
                        },
                },
        } => commands::sidecar::identity_create(display_name.clone(), public_key, cli.json),
        Command::Sidecar {
            command:
                SidecarCommand::Pairing {
                    command:
                        SidecarPairingCommand::Create {
                            remote_instance_id,
                            sidecar_id,
                            user_id,
                            ttl_seconds,
                        },
                },
        } => commands::sidecar::pairing_create(
            remote_instance_id,
            sidecar_id,
            user_id,
            *ttl_seconds,
            cli.json,
        ),
        Command::Sidecar {
            command:
                SidecarCommand::Pairing {
                    command: SidecarPairingCommand::Revoke { pairing_id },
                },
        } => commands::sidecar::pairing_revoke(pairing_id, cli.json),
        Command::Sidecar {
            command:
                SidecarCommand::Session {
                    command:
                        SidecarSessionCommand::Create {
                            remote_instance_id,
                            sidecar_id,
                            ttl_seconds,
                        },
                },
        } => commands::sidecar::session_create(
            remote_instance_id,
            sidecar_id,
            *ttl_seconds,
            cli.json,
        ),
        Command::Sidecar {
            command:
                SidecarCommand::Relay {
                    command:
                        SidecarRelayCommand::Accept {
                            remote_instance_id,
                            sidecar_id,
                            ttl_seconds,
                            tool_name,
                            scope,
                            payload_json,
                        },
                },
        } => commands::sidecar::relay_accept(
            remote_instance_id,
            sidecar_id,
            *ttl_seconds,
            tool_name,
            scope,
            payload_json,
            cli.json,
        ),
    }
}

#[derive(Clone, Copy)]
struct CommandAuditMetadata<'a> {
    tool_name: &'static str,
    scope: &'static str,
    event_type: AuditEventType,
    account: Option<&'a str>,
}

fn command_audit_metadata(command: &Command) -> Option<CommandAuditMetadata<'_>> {
    match command {
        Command::Init(_) | Command::State { .. } | Command::CompatProbe { .. } => None,
        Command::KillSwitch { command } => Some(meta(
            "ibkr_kill_switch_control",
            match command {
                KillSwitchCommand::Status => HEALTH_READ,
                KillSwitchCommand::Open { .. } => ORDERS_LIVE_SUBMIT,
                KillSwitchCommand::Close { .. } => ORDERS_LIVE_CANCEL,
            },
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Doctor => Some(meta(
            "ibkr_doctor",
            HEALTH_READ,
            AuditEventType::BackendSessionChecked,
            None,
        )),
        Command::Health => Some(meta(
            "ibkr_health",
            HEALTH_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Backend { .. } => Some(meta(
            "ibkr_backend_status",
            HEALTH_READ,
            AuditEventType::BackendSessionChecked,
            None,
        )),
        Command::Session { .. } => Some(meta(
            "ibkr_session_requirements",
            HEALTH_READ,
            AuditEventType::BackendSessionChecked,
            None,
        )),
        Command::Accounts { .. } => Some(meta(
            "ibkr_accounts_list",
            ACCOUNTS_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Approvals {
            command:
                ApprovalsCommand::Create {
                    account,
                    live_submit,
                    live_modify,
                    live_bracket,
                    ..
                },
        } if *live_submit || *live_bracket || live_modify.is_some() => Some(meta(
            "ibkr_live_approval_create",
            if live_modify.is_some() {
                ORDERS_LIVE_MODIFY
            } else {
                ORDERS_LIVE_SUBMIT
            },
            AuditEventType::LiveApprovalRecorded,
            Some(account),
        )),
        Command::Approvals {
            command: ApprovalsCommand::Create { account, .. },
        } => Some(meta(
            "ibkr_approval_create",
            ORDERS_PAPER_SUBMIT,
            AuditEventType::PaperApprovalRecorded,
            Some(account),
        )),
        Command::Account {
            command: AccountCommand::Summary { account },
        } => Some(meta(
            "ibkr_account_summary",
            PORTFOLIO_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Portfolio {
            command: PortfolioCommand::Snapshot { account },
        } => Some(meta(
            "ibkr_portfolio_snapshot",
            PORTFOLIO_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Positions {
            command: PositionsCommand::List { account },
        } => Some(meta(
            "ibkr_positions_list",
            POSITIONS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Contracts { .. } => Some(meta(
            "ibkr_contracts",
            MARKETDATA_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Market { .. } => Some(meta(
            "ibkr_marketdata",
            MARKETDATA_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Orders {
            command: OrdersCommand::List { account },
        } => Some(meta(
            "ibkr_orders_list",
            ORDERS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Orders {
            command:
                OrdersCommand::Status {
                    account,
                    broker_order_id: _,
                },
        } => Some(meta(
            "ibkr_order_status",
            ORDERS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Orders {
            command: OrdersCommand::Preview { account, .. },
        } => Some(meta(
            "ibkr_order_preview",
            ORDERS_PREVIEW,
            AuditEventType::OrderPreviewCreated,
            Some(account),
        )),
        Command::Orders {
            command: OrdersCommand::Submit { account, .. },
        } => Some(meta(
            "ibkr_paper_order_submit",
            ORDERS_PAPER_SUBMIT,
            AuditEventType::PaperOrderSubmitted,
            account.as_deref(),
        )),
        Command::Orders {
            command: OrdersCommand::Cancel { account, .. },
        } => Some(meta(
            "ibkr_paper_order_cancel",
            ORDERS_PAPER_CANCEL,
            AuditEventType::PaperOrderCancelled,
            account.as_deref(),
        )),
        Command::Orders {
            command: OrdersCommand::LiveSubmit { account, .. },
        } => Some(meta(
            "ibkr_live_order_submit",
            ORDERS_LIVE_SUBMIT,
            AuditEventType::LiveOrderLifecycleChanged,
            Some(account),
        )),
        Command::Orders {
            command: OrdersCommand::LiveCancel { account, .. },
        } => Some(meta(
            "ibkr_live_order_cancel",
            ORDERS_LIVE_CANCEL,
            AuditEventType::LiveOrderLifecycleChanged,
            Some(account),
        )),
        Command::Orders { .. } => Some(meta(
            "ibkr_order_write_refusal",
            ORDERS_READ,
            AuditEventType::ToolRefused,
            None,
        )),
        Command::Executions {
            command: ExecutionsCommand::List { account, .. },
        } => Some(meta(
            "ibkr_executions_list",
            ORDERS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Audit { .. } => Some(meta(
            "ibkr_audit",
            AUDIT_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Mcp { .. } => Some(meta(
            "ibkr_mcp_serve",
            HEALTH_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Sidecar { .. } => Some(meta(
            "ibkr_sidecar",
            HEALTH_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
    }
}

const fn meta<'a>(
    tool_name: &'static str,
    scope: &'static str,
    event_type: AuditEventType,
    account: Option<&'a str>,
) -> CommandAuditMetadata<'a> {
    CommandAuditMetadata {
        tool_name,
        scope,
        event_type,
        account,
    }
}

async fn record_command_audit(
    runtime: &CliRuntime,
    metadata: &CommandAuditMetadata<'_>,
    result: &Result<(), GatewayError>,
) -> Result<crate::internal::domain::AuditEventId, GatewayError> {
    let error_code = result.as_ref().err().map(|error| error.code);
    let status = error_code.map_or(
        AuditResultStatus::Completed,
        AuditResultStatus::for_tool_error,
    );
    let mut event = audit::build_cli_audit_event(
        metadata.tool_name,
        metadata.scope,
        metadata.event_type,
        status,
    );
    event.error_code = error_code;
    if let Some(account) = metadata.account
        && let Some(account_id) = crate::internal::domain::AccountId::new(account)
    {
        event.account_id_hash = Some(
            runtime
                .audit_hmac_key
                .compute_account_id_hash(account_id.as_str())?,
        );
    }
    let audit_event_id = event.event_id.clone();
    runtime.audit_writer.append(&event).await?;
    Ok(audit_event_id)
}

/// Maps a gateway error to CLI process exit code.
#[must_use]
pub fn exit_code(error: &crate::internal::domain::GatewayError) -> i32 {
    match error.code {
        crate::internal::domain::ErrorCode::InputMissingAccount
        | crate::internal::domain::ErrorCode::InputUnauthorizedAccount
        | crate::internal::domain::ErrorCode::InputAmbiguousAccount
        | crate::internal::domain::ErrorCode::InputAmbiguousContract
        | crate::internal::domain::ErrorCode::InputUnsupportedAssetClass
        | crate::internal::domain::ErrorCode::InputInvalidContract
        | crate::internal::domain::ErrorCode::InputInvalidTimeRange
        | crate::internal::domain::ErrorCode::MarketDataStale
        | crate::internal::domain::ErrorCode::AuditChainInvalid => 2,
        crate::internal::domain::ErrorCode::BrokerSessionRequired
        | crate::internal::domain::ErrorCode::BrokerSessionExpired
        | crate::internal::domain::ErrorCode::BrokerRequestNotSent
        | crate::internal::domain::ErrorCode::BrokerBackendUnavailable => 3,
        crate::internal::domain::ErrorCode::AuthMissingScope
        | crate::internal::domain::ErrorCode::AuthTokenMissing
        | crate::internal::domain::ErrorCode::AuthTokenInvalid
        | crate::internal::domain::ErrorCode::AuthTokenExpired
        | crate::internal::domain::ErrorCode::AuthInvalidIssuer
        | crate::internal::domain::ErrorCode::AuthInvalidAudience
        | crate::internal::domain::ErrorCode::AuthScopeNotAllowedInMvp
        | crate::internal::domain::ErrorCode::AuditReadForbidden => 4,
        crate::internal::domain::ErrorCode::BrokerRateLimited
        | crate::internal::domain::ErrorCode::BrokerCapabilityUnavailable
        | crate::internal::domain::ErrorCode::BrokerResponseInvalid => 5,
        crate::internal::domain::ErrorCode::OutputUnsafe => 6,
        crate::internal::domain::ErrorCode::ConfigInvalid
        | crate::internal::domain::ErrorCode::ConfigMissingBrokerBaseUrl
        | crate::internal::domain::ErrorCode::ConfigTlsBypassNonLocalhost
        | crate::internal::domain::ErrorCode::ConfigWriteToolsForbidden
        | crate::internal::domain::ErrorCode::ConfigRemoteMcpForbidden
        | crate::internal::domain::ErrorCode::ConfigSidecarForbidden
        | crate::internal::domain::ErrorCode::ConfigLiveTradingForbidden
        | crate::internal::domain::ErrorCode::AuthLocalOnlyMvp => 7,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::{AUDIT_READ, AuditCommand, Command, command_audit_metadata};

    #[test]
    fn audit_commands_require_audit_read_scope() {
        let command = Command::Audit {
            command: AuditCommand::Tail {
                recent_only: false,
                limit: 10,
                database_url: String::new(),
            },
        };
        let metadata = command_audit_metadata(&command);

        let Some(metadata) = metadata else {
            unreachable!("audit commands must be guarded by audit metadata");
        };
        assert_eq!(metadata.scope, AUDIT_READ);
    }
}

#[cfg(test)]
mod kill_switch_command_tests {
    use super::*;
    #[test]
    fn live_approvals_use_matching_operator_scopes() -> Result<(), Box<dyn std::error::Error>> {
        let args = [
            "ibkr-agent",
            "approvals",
            "create",
            "--account",
            "U1234567",
            "--preview-id",
            "preview",
        ];
        for (extra, scope) in [
            (vec![], ORDERS_PAPER_SUBMIT),
            (vec!["--live-submit"], ORDERS_LIVE_SUBMIT),
            (vec!["--live-bracket"], ORDERS_LIVE_SUBMIT),
            (vec!["--live-modify", "123"], ORDERS_LIVE_MODIFY),
        ] {
            let cli = Cli::try_parse_from(args.into_iter().chain(extra))?;
            assert_eq!(
                command_audit_metadata(&cli.command).ok_or("scope")?.scope,
                scope
            );
        }
        assert!(
            Cli::try_parse_from(
                args.into_iter()
                    .chain(["--live-submit", "--live-modify", "123"])
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn operator_can_address_the_running_gate_through_durable_control_commands() {
        assert!(
            Cli::try_parse_from([
                "ibkr-agent",
                "kill-switch",
                "close",
                "--reason",
                "operator stop"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["ibkr-agent", "kill-switch", "status"]).is_ok());
    }
}
