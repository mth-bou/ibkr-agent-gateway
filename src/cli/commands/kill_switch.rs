//! Durable operator control shared with running MCP servers.
use crate::cli::{KillSwitchCommand, output::print_output};
use crate::internal::{
    audit::SqliteAuditWriter,
    domain::{ErrorCode, GatewayError, LocalUserId},
    orders::KillSwitch,
};

pub async fn run(
    writer: &SqliteAuditWriter,
    command: &KillSwitchCommand,
    live_enabled: bool,
    json: bool,
) -> Result<(), GatewayError> {
    let gate = match command {
        KillSwitchCommand::Status => writer.live_kill_switch().await?,
        KillSwitchCommand::Open { reason } | KillSwitchCommand::Close { reason } => {
            if reason.trim().is_empty() || reason.len() > 512 {
                return Err(GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Operator reason must contain 1 to 512 bytes",
                    false,
                    None,
                ));
            }
            let open = matches!(command, KillSwitchCommand::Open { .. });
            if open && !live_enabled {
                return Err(GatewayError::new(
                    ErrorCode::LiveTradingDisabled,
                    "Live configuration must be enabled before opening its gate",
                    false,
                    None,
                ));
            }
            let user = LocalUserId::from_static("local-user");
            let gate = if open {
                KillSwitch::open(user, reason)
            } else {
                KillSwitch::closed(user, reason)
            };
            writer.set_live_kill_switch(&gate).await?;
            gate
        }
    };
    print_output(
        json,
        if gate.is_open() {
            "live kill switch open"
        } else {
            "live kill switch closed"
        },
        &gate,
    )
}
