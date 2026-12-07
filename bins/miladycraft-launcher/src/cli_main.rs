mod headless;
mod open_ext;

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

use crate::headless::HeadlessCmd;

#[derive(Parser, Debug)]
#[command(
    name = "miladycraft-cli",
    version,
    about = "Headless CLI for Miladycraft Launcher (instances, Eclipse Temurin Java, auth, pack sync, runtime prepare)"
)]
struct Cli {
    /// Store all launcher data beside the executable (`./data`).
    #[arg(long, global = true)]
    portable: bool,

    /// Override the launcher data directory.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    cmd: HeadlessCmd,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    headless::run(cli.cmd, cli.data_dir, cli.portable).await
}
