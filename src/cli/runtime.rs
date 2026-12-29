//! CLI runtime construction from defaults or a config file.

use super::{OrderBrokerChoice, profile::StdioMode};
use crate::internal::audit::{AuditHmacKey, SqliteAuditWriter};
use crate::internal::auth::{LOCAL_SCOPES, ScopeSet};
use crate::internal::backend::{
    BackendFactoryConfig, IbkrBackend, factory::create_backend_with_local_ca,
};
use crate::internal::config::{
    AuditRetentionConfig, LiveTradingConfig, PaperTradingConfig, RemoteMcpConfig, SidecarConfig,
    validate_audit_retention_config, validate_client_portal_url, validate_live_trading_config,
    validate_paper_trading_config, validate_remote_mcp_config, validate_sidecar_config,
};
use crate::internal::cpapi::{ClientPortalClient, ClientPortalLiveWriter, ClientPortalPaperWriter};
use crate::internal::domain::{
    AccountId, BrokerBackendKind, ErrorCode, GatewayError, MarketDataPolicy,
};
use crate::internal::orders::{
    LiveOrderWriter, LocalCandidateLiveWriter, LocalCandidatePaperWriter, PaperOrderWriter,
    RefusingLiveWriter, RefusingPaperWriter, recover_pending_order_idempotency,
};
use crate::internal::risk::LiveLimitPolicy;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use url::Url;

const DEFAULT_DEV_AUDIT_KEY: &[u8] = b"ibkr-agent-gateway-local-dev-audit-key-0001";
static NEXT_TEST_AUDIT_ID: AtomicU64 = AtomicU64::new(1);

/// Runtime dependencies shared by all CLI commands.
pub struct CliRuntime {
    /// Broker backend selected for this invocation.
    pub backend: Box<dyn IbkrBackend>,
    /// Durable audit and workflow state.
    pub audit_writer: SqliteAuditWriter,
    /// Audit HMAC key shared with backend account hashing.
    pub audit_hmac_key: Arc<AuditHmacKey>,
    /// Local scopes granted to this CLI invocation.
    pub scopes: ScopeSet,
    /// Live lifecycle reconciliation interval in seconds.
    pub live_reconciler_interval_seconds: u64,
    /// Validated live trading configuration.
    pub live_trading_config: LiveTradingConfig,
    /// Explicit operator-owned limits; no policy is synthesized from its id.
    pub live_limit_policy: Option<LiveLimitPolicy>,
    /// Validated deployment-owned paper enablement and account allowlist.
    pub paper_trading_config: PaperTradingConfig,
    /// Remote MCP configuration loaded from the CLI config file.
    pub remote_mcp_config: RemoteMcpConfig,
    /// Sidecar relay configuration loaded from the CLI config file.
    pub sidecar_config: SidecarConfig,
    pub(super) backend_kind: BrokerBackendKind,
    pub(super) stdio_mode: StdioMode,
    client_portal_base_url: Option<Url>,
    local_ca_file: Option<PathBuf>,
    verify_tls: bool,
}

pub(super) async fn recover_orders(
    audit_writer: &SqliteAuditWriter,
    backend: &dyn IbkrBackend,
) -> Result<(), GatewayError> {
    recover_pending_order_idempotency(audit_writer, backend).await?;
    audit_writer
        .rebuild_live_order_pending_from_idempotency()
        .await?;
    Ok(())
}

impl CliRuntime {
    /// Builds the runtime from an optional CLI config path.
    pub async fn load(config_path: Option<&Path>) -> Result<Self, GatewayError> {
        let config = match config_path {
            Some(path) => CliRuntimeConfig::from_file(path)?,
            None => CliRuntimeConfig::dev_default()?,
        };

        let audit_hmac_key = Arc::new(AuditHmacKey::new(config.audit_hmac_secret)?);
        let mut backend = if config.backend == BrokerBackendKind::Fake
            && config.fixture_root.is_none()
            && config.local_ca_file.is_none()
        {
            crate::internal::backend::factory::create_demo_backend(config.market_data_policy)?
        } else {
            create_backend_with_local_ca(
                BackendFactoryConfig {
                    backend: config.backend,
                    fixture_root: config.fixture_root.unwrap_or_default(),
                    client_portal_base_url: config.client_portal_base_url.clone(),
                    verify_tls: config.verify_tls,
                    audit_hmac_key: audit_hmac_key.clone(),
                },
                config.market_data_policy,
                config.local_ca_file.as_deref(),
            )?
        };
        backend.set_preview_accounts(
            &config.paper_trading_config.allowed_accounts,
            &config.live_trading_config.allowed_accounts,
        );
        let audit_writer =
            SqliteAuditWriter::connect(&config.audit_database_url, audit_hmac_key.clone()).await?;
        Ok(Self {
            backend,
            audit_writer,
            audit_hmac_key,
            scopes: config.scopes,
            stdio_mode: config.stdio_mode,
            live_reconciler_interval_seconds: config.live_reconciler_interval_seconds,
            live_trading_config: config.live_trading_config,
            live_limit_policy: config.live_limit_policy,
            paper_trading_config: config.paper_trading_config,
            remote_mcp_config: config.remote_mcp_config,
            sidecar_config: config.sidecar_config,
            backend_kind: config.backend,
            client_portal_base_url: config.client_portal_base_url,
            local_ca_file: config.local_ca_file,
            verify_tls: config.verify_tls,
        })
    }

    fn client_portal_writer_client(&self) -> Result<ClientPortalClient, GatewayError> {
        if self.backend_kind != BrokerBackendKind::ClientPortalGateway {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Client Portal writers require the Client Portal Gateway backend",
                false,
                Some("Configure broker.backend: client_portal_gateway".to_string()),
            ));
        }
        let base_url = self.client_portal_base_url.clone().ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigMissingBrokerBaseUrl,
                "Client Portal Gateway base URL is required for order writes",
                false,
                Some("Configure broker.base_url".to_string()),
            )
        })?;
        ClientPortalClient::with_local_ca_file(
            base_url,
            self.verify_tls,
            self.local_ca_file.as_deref(),
        )
    }

    pub(super) fn writer_choice(&self, choice: Option<OrderBrokerChoice>) -> OrderBrokerChoice {
        choice.unwrap_or(match self.backend_kind {
            BrokerBackendKind::Fake => OrderBrokerChoice::LocalCandidate,
            _ => OrderBrokerChoice::Refusing,
        })
    }

    /// Builds an explicit paper writer; a real writer requires the real read backend.
    pub fn paper_order_writer(
        &self,
        choice: crate::cli::PaperBrokerChoice,
    ) -> Result<Box<dyn PaperOrderWriter>, GatewayError> {
        match choice {
            crate::cli::PaperBrokerChoice::LocalCandidate => {
                Ok(Box::new(LocalCandidatePaperWriter))
            }
            crate::cli::PaperBrokerChoice::Refusing => Ok(Box::new(RefusingPaperWriter)),
            crate::cli::PaperBrokerChoice::ClientPortal => Ok(Box::new(
                ClientPortalPaperWriter::with_config(
                    self.client_portal_writer_client()?,
                    self.paper_trading_config.clone(),
                )
                .with_ticket_store(self.audit_writer.clone()),
            )),
        }
    }

    /// Builds the live order writer selected by the CLI.
    pub fn live_order_writer(
        &self,
        choice: crate::cli::LiveBrokerChoice,
    ) -> Result<Box<dyn LiveOrderWriter>, GatewayError> {
        match choice {
            crate::cli::LiveBrokerChoice::LocalCandidate => Ok(Box::new(LocalCandidateLiveWriter)),
            crate::cli::LiveBrokerChoice::Refusing => Ok(Box::new(RefusingLiveWriter)),
            crate::cli::LiveBrokerChoice::ClientPortal => Ok(Box::new(
                ClientPortalLiveWriter::new(self.client_portal_writer_client()?)
                    .with_ticket_store(self.audit_writer.clone()),
            )),
        }
    }
}

struct CliRuntimeConfig {
    market_data_policy: MarketDataPolicy,
    backend: BrokerBackendKind,
    fixture_root: Option<PathBuf>,
    client_portal_base_url: Option<Url>,
    local_ca_file: Option<PathBuf>,
    verify_tls: bool,
    audit_database_url: String,
    audit_hmac_secret: Vec<u8>,
    scopes: ScopeSet,
    stdio_mode: StdioMode,
    live_reconciler_interval_seconds: u64,
    live_trading_config: LiveTradingConfig,
    live_limit_policy: Option<LiveLimitPolicy>,
    paper_trading_config: PaperTradingConfig,
    remote_mcp_config: RemoteMcpConfig,
    sidecar_config: SidecarConfig,
}

impl CliRuntimeConfig {
    fn dev_default() -> Result<Self, GatewayError> {
        let audit_path = default_dev_audit_path();
        Ok(Self {
            backend: BrokerBackendKind::Fake,
            stdio_mode: StdioMode::Standard,
            market_data_policy: MarketDataPolicy::default(),
            fixture_root: None,
            client_portal_base_url: None,
            local_ca_file: None,
            verify_tls: true,
            audit_database_url: sqlite_url_from_path(&audit_path)?,
            audit_hmac_secret: DEFAULT_DEV_AUDIT_KEY.to_vec(),
            scopes: ScopeSet::local_with_live(LOCAL_SCOPES.iter().copied())?,
            live_reconciler_interval_seconds: default_live_reconciler_interval_seconds(),
            live_trading_config: LiveTradingConfig::default(),
            live_limit_policy: None,
            paper_trading_config: PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![AccountId::from_static("DU1234567")],
            },
            remote_mcp_config: RemoteMcpConfig::default(),
            sidecar_config: SidecarConfig::default(),
        })
    }

    fn from_file(path: &Path) -> Result<Self, GatewayError> {
        if !path.is_file() {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "CLI configuration file is missing or inaccessible",
                false,
                Some("Pass a valid --config path".to_string()),
            ));
        }

        let file_config = config::Config::builder()
            .add_source(config::File::from(path))
            .build()
            .map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Unable to read or parse CLI configuration",
                    false,
                    Some("Check file permissions and the JSON or YAML syntax".to_string()),
                )
            })?
            .try_deserialize::<CliConfigFile>()
            .map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Invalid CLI configuration fields",
                    false,
                    Some("Check the configuration fields. Use either auth.profile or auth.enabled_scopes".to_string()),
                )
            })?;

        let paper_trading_config = file_config.paper_trading.into_paper_config()?;
        let backend = parse_backend(&file_config.broker.backend)?;
        let client_portal_base_url = match backend {
            BrokerBackendKind::Fake => None,
            BrokerBackendKind::ClientPortalGateway | BrokerBackendKind::SidecarRelay => Some(
                parse_url(file_config.broker.base_url.as_deref(), "broker.base_url")?,
            ),
        };
        let verify_tls = !file_config
            .broker
            .allow_insecure_tls_for_localhost
            .unwrap_or(false);
        if let Some(base_url) = &client_portal_base_url {
            validate_client_portal_url(base_url, verify_tls)?;
        }
        let audit_database_url = sqlite_url_from_config_path(&file_config.audit.sqlite_path)?;
        let audit_hmac_secret = file_config.audit.secret()?.into_bytes();
        let (scopes, stdio_mode) = match file_config.auth {
            AuthConfigFile::Explicit { enabled_scopes } => (
                ScopeSet::local_with_live(enabled_scopes)?,
                StdioMode::Standard,
            ),
            AuthConfigFile::Preset { profile } => (
                profile.scopes(
                    paper_trading_config.enabled,
                    file_config.live_trading.enabled,
                )?,
                profile.stdio_mode(backend),
            ),
        };
        let safety_live_enabled = file_config.safety.live_trading_enabled;
        let remote_mcp_safety_enabled = file_config.safety.remote_mcp_enabled;
        let sidecar_safety_enabled = file_config.safety.sidecar_enabled;
        let live_limit_policy = file_config.live_trading.limit_policy.clone();
        let live_trading_config = file_config.live_trading.into_live_config()?;
        if live_trading_config.enabled {
            crate::cli::commands::orders_live::configured_live_limit_policy(
                &live_trading_config,
                live_limit_policy.as_ref(),
            )?;
        }
        validate_live_trading_config(&live_trading_config, safety_live_enabled)?;
        let audit_retention = file_config.audit.audit_retention_config();
        validate_audit_retention_config(
            &audit_retention,
            live_trading_config.enabled || safety_live_enabled,
        )?;
        let live_reconciler_interval_seconds =
            live_trading_config.reconciler_interval_seconds.max(1);
        let remote_mcp_config = file_config.remote_mcp.into_remote_mcp_config()?;
        validate_remote_mcp_config(&remote_mcp_config, remote_mcp_safety_enabled)?;
        let sidecar_config = file_config.sidecar.into_sidecar_config()?;
        validate_sidecar_config(
            &sidecar_config,
            sidecar_safety_enabled,
            remote_mcp_config.enabled,
        )?;

        Ok(Self {
            backend,
            market_data_policy: file_config.market_data,
            fixture_root: file_config.broker.fixture_root.map(PathBuf::from),
            client_portal_base_url,
            local_ca_file: file_config.broker.local_ca_file,
            verify_tls,
            audit_database_url,
            audit_hmac_secret,
            scopes,
            stdio_mode,
            live_reconciler_interval_seconds,
            live_trading_config,
            live_limit_policy,
            paper_trading_config,
            remote_mcp_config,
            sidecar_config,
        })
    }
}

const fn default_live_reconciler_interval_seconds() -> u64 {
    5
}

fn default_dev_audit_path() -> PathBuf {
    let filename = if running_under_cargo_test() {
        let id = NEXT_TEST_AUDIT_ID.fetch_add(1, Ordering::Relaxed);
        format!("ibkr-agent-gateway-cli-{}-{id}.sqlite3", std::process::id())
    } else {
        "ibkr-agent-gateway-cli.sqlite3".to_string()
    };
    std::env::temp_dir().join(filename)
}

fn running_under_cargo_test() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .is_some_and(|parent| parent.ends_with("deps"))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CliConfigFile {
    broker: BrokerConfigFile,
    #[serde(default)]
    market_data: MarketDataPolicy,
    auth: AuthConfigFile,
    audit: AuditConfigFile,
    #[serde(default)]
    safety: SafetyConfigFile,
    #[serde(default)]
    live_trading: LiveTradingConfigFile,
    #[serde(default)]
    paper_trading: PaperTradingConfigFile,
    #[serde(default)]
    remote_mcp: RemoteMcpConfigFile,
    #[serde(default)]
    sidecar: SidecarConfigFile,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrokerConfigFile {
    backend: String,
    base_url: Option<String>,
    #[serde(default)]
    fixture_root: Option<String>,
    local_ca_file: Option<PathBuf>,
    #[serde(default)]
    allow_insecure_tls_for_localhost: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum AuthConfigFile {
    Explicit { enabled_scopes: Vec<String> },
    Preset { profile: super::profile::Profile },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditConfigFile {
    sqlite_path: String,
    hmac_secret_env: Option<String>,
    hmac_secret_file: Option<PathBuf>,
    #[serde(default)]
    live_write_retention_days: Option<u32>,
    #[serde(default)]
    export_required_before_purge: Option<bool>,
    #[serde(default)]
    immutable_live_events: Option<bool>,
}

impl AuditConfigFile {
    fn secret(&self) -> Result<String, GatewayError> {
        match (&self.hmac_secret_env, &self.hmac_secret_file) {
            (Some(env), None) => secret_from_env(env, "audit.hmac_secret_env"),
            (None, Some(path)) => super::secret_file::read(path),
            _ => Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Configure exactly one of audit.hmac_secret_env or audit.hmac_secret_file",
                false,
                Some("Use init to generate a persistent local audit key".into()),
            )),
        }
    }

    fn audit_retention_config(&self) -> AuditRetentionConfig {
        let defaults = AuditRetentionConfig::default();
        AuditRetentionConfig {
            live_write_retention_days: self
                .live_write_retention_days
                .unwrap_or(defaults.live_write_retention_days),
            export_required_before_purge: self
                .export_required_before_purge
                .unwrap_or(defaults.export_required_before_purge),
            immutable_live_events: self
                .immutable_live_events
                .unwrap_or(defaults.immutable_live_events),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SafetyConfigFile {
    #[serde(default)]
    remote_mcp_enabled: bool,
    #[serde(default)]
    live_trading_enabled: bool,
    #[serde(default)]
    sidecar_enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PaperTradingConfigFile {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    allowed_accounts: Vec<String>,
}

impl PaperTradingConfigFile {
    fn into_paper_config(self) -> Result<PaperTradingConfig, GatewayError> {
        let allowed_accounts = self.allowed_accounts.into_iter().map(|value| {
            let account = AccountId::new(value).ok_or_else(|| GatewayError::new(ErrorCode::ConfigInvalid,"Invalid paper account allowlist",false,None))?;
            if !crate::internal::cpapi::orders_write::is_paper_account(&account) {
                return Err(GatewayError::new(ErrorCode::ConfigInvalid,"paper_trading.allowed_accounts requires explicit DU paper account identifiers",false,None));
            }
            Ok(account)
        }).collect::<Result<Vec<_>,GatewayError>>()?;
        let config = PaperTradingConfig {
            enabled: self.enabled,
            allowed_accounts,
        };
        validate_paper_trading_config(&config)?;
        Ok(config)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveTradingConfigFile {
    #[serde(default)]
    limit_policy: Option<LiveLimitPolicy>,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    allowed_accounts: Vec<String>,
    #[serde(default)]
    risk_policy_id: Option<String>,
    #[serde(default)]
    paper_to_live_checklist_acknowledged: bool,
    #[serde(default)]
    reconciler_interval_seconds: Option<u64>,
}

impl LiveTradingConfigFile {
    fn into_live_config(self) -> Result<LiveTradingConfig, GatewayError> {
        let allowed_accounts = self
            .allowed_accounts
            .into_iter()
            .map(|account| {
                AccountId::new(account).ok_or_else(|| {
                    GatewayError::new(
                        ErrorCode::ConfigInvalid,
                        "live_trading.allowed_accounts contains an invalid account id",
                        false,
                        Some("Use valid IBKR account identifiers".to_string()),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(LiveTradingConfig {
            enabled: self.enabled,
            allowed_accounts,
            risk_policy_id: self.risk_policy_id,
            paper_to_live_checklist_acknowledged: self.paper_to_live_checklist_acknowledged,
            reconciler_interval_seconds: self
                .reconciler_interval_seconds
                .unwrap_or_else(default_live_reconciler_interval_seconds)
                .max(1),
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteMcpConfigFile {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    bind_address: Option<String>,
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    issuer: Option<String>,
    #[serde(default)]
    jwks_url: Option<String>,
    #[serde(default)]
    metadata_url: Option<String>,
    #[serde(default)]
    audiences: Vec<String>,
    #[serde(default)]
    allowed_scopes: Vec<String>,
    #[serde(default)]
    clock_skew_seconds: Option<u64>,
    #[serde(default)]
    rate_limit_max_requests: Option<u32>,
    #[serde(default)]
    rate_limit_window_seconds: Option<u64>,
    #[serde(default)]
    max_connections: Option<usize>,
    #[serde(default)]
    token_id_hmac_secret_env: Option<String>,
    #[serde(default)]
    token_id_hmac_secret_file: Option<PathBuf>,
    #[serde(default)]
    token_id_hmac_secret: Option<String>,
}
impl std::fmt::Debug for RemoteMcpConfigFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteMcpConfigFile")
            .field("token_id_hmac_secret", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl RemoteMcpConfigFile {
    fn into_remote_mcp_config(self) -> Result<RemoteMcpConfig, GatewayError> {
        let token_id_hmac_secret = match (
            self.token_id_hmac_secret_env.as_deref(),
            self.token_id_hmac_secret,
            self.token_id_hmac_secret_file,
        ) {
            (None, None, Some(path)) => Some(super::secret_file::read(&path)?),
            (_, _, Some(_)) | (Some(_), Some(_), None) => {
                return Err(GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Remote token HMAC key sources cannot be combined",
                    false,
                    None,
                ));
            }
            (Some(env_name), None, None) if !env_name.trim().is_empty() => Some(secret_from_env(
                env_name,
                "remote_mcp.token_id_hmac_secret_env",
            )?),
            (None, Some(secret), None) if !secret.trim().is_empty() => Some(secret),
            _ => None,
        };

        Ok(RemoteMcpConfig {
            enabled: self.enabled,
            bind_address: self
                .bind_address
                .unwrap_or_else(|| RemoteMcpConfig::default().bind_address),
            resource: parse_optional_url(self.resource, "remote_mcp.resource")?,
            issuer: parse_optional_url(self.issuer, "remote_mcp.issuer")?,
            jwks_url: parse_optional_url(self.jwks_url, "remote_mcp.jwks_url")?,
            metadata_url: parse_optional_url(self.metadata_url, "remote_mcp.metadata_url")?,
            audiences: self.audiences,
            allowed_scopes: self.allowed_scopes,
            clock_skew_seconds: self
                .clock_skew_seconds
                .unwrap_or_else(|| RemoteMcpConfig::default().clock_skew_seconds),
            rate_limit_max_requests: self
                .rate_limit_max_requests
                .unwrap_or_else(|| RemoteMcpConfig::default().rate_limit_max_requests),
            rate_limit_window_seconds: self
                .rate_limit_window_seconds
                .unwrap_or_else(|| RemoteMcpConfig::default().rate_limit_window_seconds),
            max_connections: self
                .max_connections
                .unwrap_or_else(|| RemoteMcpConfig::default().max_connections),
            token_id_hmac_secret,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SidecarConfigFile {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    remote_relay_url: Option<String>,
    #[serde(default)]
    local_client_portal_base_url: Option<String>,
    #[serde(default)]
    heartbeat_interval_seconds: Option<u64>,
    #[serde(default)]
    heartbeat_timeout_seconds: Option<u64>,
}

impl SidecarConfigFile {
    fn into_sidecar_config(self) -> Result<SidecarConfig, GatewayError> {
        let defaults = SidecarConfig::default();
        Ok(SidecarConfig {
            enabled: self.enabled,
            remote_relay_url: parse_optional_url(
                self.remote_relay_url,
                "sidecar.remote_relay_url",
            )?,
            local_client_portal_base_url: parse_optional_url(
                self.local_client_portal_base_url,
                "sidecar.local_client_portal_base_url",
            )?,
            heartbeat_interval_seconds: self
                .heartbeat_interval_seconds
                .unwrap_or(defaults.heartbeat_interval_seconds),
            heartbeat_timeout_seconds: self
                .heartbeat_timeout_seconds
                .unwrap_or(defaults.heartbeat_timeout_seconds),
        })
    }
}

fn parse_backend(value: &str) -> Result<BrokerBackendKind, GatewayError> {
    match value {
        "fake" => Ok(BrokerBackendKind::Fake),
        "client_portal_gateway" => Ok(BrokerBackendKind::ClientPortalGateway),
        "sidecar_relay" => Ok(BrokerBackendKind::SidecarRelay),
        _ => Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Unsupported broker backend",
            false,
            Some("Set broker.backend to fake, client_portal_gateway or sidecar_relay".to_string()),
        )),
    }
}

fn parse_url(value: Option<&str>, field: &str) -> Result<Url, GatewayError> {
    let Some(value) = value else {
        return Err(GatewayError::new(
            ErrorCode::ConfigMissingBrokerBaseUrl,
            format!("{field} is required for Client Portal Gateway"),
            false,
            Some("Configure broker.base_url".to_string()),
        ));
    };
    Url::parse(value).map_err(|_| {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            format!("{field} must be a valid URL"),
            false,
            Some("Use a valid Client Portal Gateway URL".to_string()),
        )
    })
}

fn parse_optional_url(value: Option<String>, field: &str) -> Result<Option<Url>, GatewayError> {
    value
        .map(|value| {
            Url::parse(&value).map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    format!("{field} must be a valid URL"),
                    false,
                    Some(format!("Configure a valid URL for {field}")),
                )
            })
        })
        .transpose()
}

pub(super) fn secret_from_env(
    env_name: &str,
    setting: &'static str,
) -> Result<String, GatewayError> {
    std::env::var(env_name).map_err(|_| {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            format!("The environment variable configured by {setting} is unavailable"),
            false,
            Some("Set the configured environment variable to a UTF-8 value".to_string()),
        )
    })
}

fn sqlite_url_from_config_path(value: &str) -> Result<String, GatewayError> {
    if value.starts_with("sqlite:") {
        prepare_sqlite_url(value.to_owned(), None)
    } else {
        sqlite_url_from_path(Path::new(value))
    }
}

fn sqlite_url_from_path(path: &Path) -> Result<String, GatewayError> {
    prepare_sqlite_url(format!("sqlite://{}?mode=rwc", path.display()), Some(path))
}

fn prepare_sqlite_url(url: String, literal: Option<&Path>) -> Result<String, GatewayError> {
    let invalid = || {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Invalid or ambiguous audit.sqlite_path",
            false,
            Some("Verify the database path or use an explicit SQLite URL".into()),
        )
    };
    // Resolve the same filename as the writer before creating any directories.
    // A literal filename must never be silently changed by URL decoding.
    let options = url
        .parse::<sqlx_sqlite::SqliteConnectOptions>()
        .map_err(|_| invalid())?;
    let path = options.get_filename();
    if literal
        .is_some_and(|raw| raw != Path::new(":memory:") && raw.as_os_str() != path.as_os_str())
    {
        return Err(invalid());
    }
    if path.as_os_str().to_string_lossy().trim().is_empty()
        && !url.split_once('?').is_some_and(|(_, query)| {
            url::form_urlencoded::parse(query.as_bytes())
                .any(|(key, value)| key == "mode" && value == "memory")
        })
    {
        return Err(invalid());
    }
    create_sqlite_parent(path)?;
    Ok(url)
}

fn create_sqlite_parent(path: &Path) -> Result<(), GatewayError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|_| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Unable to create the audit directory",
                true,
                Some("Create the audit directory or change audit.sqlite_path".to_string()),
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
