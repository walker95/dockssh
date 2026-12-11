//! dockssh: one binary. `dockssh --server` runs the daemon; anything else is the CLI.

mod authz;
mod cli;
mod commands;
mod daemon;
mod docker;
mod log;
mod metrics;
mod session;
mod store;
mod tunnel;

use std::{process::ExitCode, time::Duration};

use clap::Parser;
use tracing_subscriber::EnvFilter;

use cli::Cli;

#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() -> ExitCode {
    let cli = Cli::parse();

    if cli.server {
        if cli.command.is_some() {
            eprintln!("error: --server runs the daemon and takes no subcommand");
            return ExitCode::from(commands::EXIT_INVALID);
        }
        return run_server(&cli);
    }

    match cli.command {
        Some(cmd) => commands::run(&cli.run_dir, cmd),
        // arg_required_else_help already printed help and exited; kept for safety.
        None => ExitCode::from(commands::EXIT_INVALID),
    }
}

fn run_server(cli: &Cli) -> ExitCode {
    let level = cli.log_level;
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(log::directive(level)))
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start runtime: {e}");
            return ExitCode::from(commands::EXIT_GENERIC);
        }
    };

    let known_hosts = cli
        .known_hosts
        .clone()
        .unwrap_or_else(|| cli.state_dir.join("known_hosts"));
    let cfg = daemon::Config {
        run_dir: cli.run_dir.clone(),
        state_dir: cli.state_dir.clone(),
        group: cli.group.clone(),
        known_hosts,
        connect_timeout: Duration::from_secs(cli.connect_timeout),
        channel_timeout: Duration::from_secs(cli.channel_timeout),
        knobs: tunnel::Knobs {
            probe_interval: Duration::from_secs(cli.probe_interval),
            unhealthy_cooldown: Duration::from_secs(cli.unhealthy_cooldown),
            max_rounds: cli.max_rounds,
            backoff_base: Duration::from_millis(cli.backoff_base_ms),
            backoff_max: Duration::from_secs(cli.backoff_max),
            wait_limit: Duration::from_secs(cli.wait_limit),
        },
    };
    let result = runtime.block_on(async {
        let d = daemon::Daemon::start(cfg).await?;
        d.serve().await
    });
    match result {
        Ok(()) => ExitCode::from(commands::EXIT_OK),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(commands::EXIT_GENERIC)
        }
    }
}
