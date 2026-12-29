//! Command-line arguments shared by the library and binary.

use super::{commands, init};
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
    Preview(Box<commands::orders_preview::PreviewRequest>),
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
        /// Include executions at or after this RFC 3339 instant within the broker's returned history.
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
        database: PathBuf,
        #[arg(long)]
        output: PathBuf,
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
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[command(flatten)]
        key: StateKey,
    },
}

/// Original audit key source for an offline snapshot.
#[derive(Debug, clap::Args)]
#[group(required = true, multiple = false)]
pub struct StateKey {
    #[arg(long)]
    pub(super) hmac_secret_env: Option<String>,
    #[arg(long)]
    pub(super) hmac_secret_file: Option<PathBuf>,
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
        settings: PathBuf,
    },
    /// Run the local outbound-only sidecar daemon.
    Run {
        /// Explicit daemon settings file.
        #[arg(long)]
        settings: PathBuf,
    },
    /// Revoke the configured pairing durably, including on running relays.
    Revoke {
        /// Explicit relay settings file.
        #[arg(long)]
        settings: PathBuf,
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

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn all_cli_commands_satisfy_clap_constraints() {
        Cli::command().debug_assert();
    }
}
