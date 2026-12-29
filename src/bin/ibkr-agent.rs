//! Operator CLI entrypoint for `ibkr-agent`.

use clap::Parser;
use ibkr_agent_gateway::cli::Cli;

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let json = cli.json;
    if let Err(error) = ibkr_agent_gateway::cli::run(cli).await {
        ibkr_agent_gateway::cli::output::print_error(&error, json);
        std::process::exit(ibkr_agent_gateway::cli::exit_code(&error));
    }
}
