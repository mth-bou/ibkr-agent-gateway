use ibkr_agent_gateway::prelude::*;

#[tokio::main]
async fn main() -> Result<(), GatewayError> {
    let gateway = Gateway::new(GatewayConfig::fake_local())?;

    // Keep session and account data out of logs.
    let _session = gateway.session_status().await?;
    let _accounts = gateway.list_accounts().await?;
    Ok(())
}
