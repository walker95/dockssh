use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// How much the daemon logs. Each level includes the ones before it in severity.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
#[value(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    Notice,
    Info,
    Debug,
    Trace,
}

pub const TOP_EXAMPLES: &str = "\
Examples:
  dockssh create ci --host 10.0.0.5 --key /etc/dockssh/id_ed25519 --context
  dockssh list
  DOCKER_HOST=$(dockssh create ci --host 10.0.0.5 --key /etc/dockssh/id_ed25519 --print-uri) docker ps
  dockssh completions bash > /etc/bash_completion.d/dockssh

Daemon (systemd runs this):
  dockssh --server --state-dir /var/lib/dockssh --run-dir /run/dockssh";

const CREATE_EXAMPLES: &str = "\
Examples:
  dockssh create ci --host 10.0.0.5
  dockssh create swarm --host 10.0.1.1 --host 10.0.1.2 --host 10.0.1.3 --key /etc/dockssh/id_ed25519 --context
  dockssh create ci --host 10.0.0.5 --key /etc/dockssh/id_ed25519 --print-uri";

const DESTROY_EXAMPLES: &str = "\
Examples:
  dockssh destroy ci
  dockssh destroy swarm --force";

const LIST_EXAMPLES: &str = "\
Examples:
  dockssh list
  dockssh list --json";

const INSPECT_EXAMPLES: &str = "\
Examples:
  dockssh inspect swarm
  dockssh inspect swarm --json";

const PRUNE_EXAMPLES: &str = "\
Examples:
  dockssh prune --dry-run
  dockssh prune";

const WAKE_EXAMPLES: &str = "\
Examples:
  dockssh wake ci";

const SLEEP_EXAMPLES: &str = "\
Examples:
  dockssh sleep ci";

const DB_EXAMPLES: &str = "\
Examples:
  dockssh db list
  dockssh db get ci
  sudo dockssh db repair
  sudo dockssh db repair --apply";

const METRICS_EXAMPLES: &str = "\
Examples:
  dockssh metrics";

const COMPLETIONS_EXAMPLES: &str = "\
Examples:
  dockssh completions bash
  dockssh completions zsh";

#[derive(Parser, Debug)]
#[command(
    name = "dockssh",
    version,
    about = "Multiplex Docker API access to remote hosts over one SSH session",
    long_about = "dockssh gives local Docker clients a Unix socket per tunnel. \
Every Docker request is carried over one shared SSH session to a remote docker.sock. \
Run without arguments for the CLI; run with --server for the daemon.",
    arg_required_else_help = true,
    after_help = TOP_EXAMPLES
)]
pub struct Cli {
    /// Run the daemon in the foreground. Takes no subcommand.
    #[arg(long)]
    pub server: bool,

    /// Directory holding ctl.sock and the per-tunnel sockets.
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_RUN_DIR",
        default_value = "/run/dockssh",
        value_name = "DIR"
    )]
    pub run_dir: PathBuf,

    /// Log level of the daemon (server mode): error, warn, notice, info, debug, trace.
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_LOG",
        value_enum,
        default_value = "info",
        value_name = "LEVEL"
    )]
    pub log_level: LogLevel,

    /// Directory holding the state database (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_STATE_DIR",
        default_value = "/var/lib/dockssh",
        value_name = "DIR"
    )]
    pub state_dir: PathBuf,

    /// Group allowed to use the control socket. Root is always allowed.
    /// Known-hosts file for SSH host key checks (server mode). Defaults to <state-dir>/known_hosts.
    #[arg(long, global = true, env = "DOCKSSH_KNOWN_HOSTS", value_name = "PATH")]
    pub known_hosts: Option<PathBuf>,

    /// Seconds allowed for the TCP connect and SSH handshake together (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_CONNECT_TIMEOUT",
        default_value_t = 10,
        value_name = "SECS"
    )]
    pub connect_timeout: u64,

    /// Seconds allowed to open one channel to the remote socket (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_CHANNEL_TIMEOUT",
        default_value_t = 10,
        value_name = "SECS"
    )]
    pub channel_timeout: u64,

    /// Seconds between latency probes of every target (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_PROBE_INTERVAL",
        default_value_t = 60,
        value_name = "SECS"
    )]
    pub probe_interval: u64,

    /// Seconds a host stays out of rotation after a failure (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_UNHEALTHY_COOLDOWN",
        default_value_t = 60,
        value_name = "SECS"
    )]
    pub unhealthy_cooldown: u64,

    /// Consecutive failed connect rounds before a tunnel is marked failed (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_MAX_ROUNDS",
        default_value_t = 10,
        value_name = "N"
    )]
    pub max_rounds: u32,

    /// Backoff base in milliseconds; doubles each round (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_BACKOFF_BASE_MS",
        default_value_t = 500,
        value_name = "MS"
    )]
    pub backoff_base_ms: u64,

    /// Backoff cap in seconds (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_BACKOFF_MAX",
        default_value_t = 30,
        value_name = "SECS"
    )]
    pub backoff_max: u64,

    /// Seconds a new client waits for a session before it is refused (server mode).
    #[arg(
        long,
        global = true,
        env = "DOCKSSH_WAIT_LIMIT",
        default_value_t = 30,
        value_name = "SECS"
    )]
    pub wait_limit: u64,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Register a tunnel and create its local socket.
    #[command(after_help = CREATE_EXAMPLES)]
    Create(CreateArgs),

    /// Remove a tunnel, its socket, and its Docker context.
    #[command(after_help = DESTROY_EXAMPLES)]
    Destroy {
        name: String,
        /// Destroy even if the tunnel is active.
        #[arg(long)]
        force: bool,
    },

    /// List tunnels and their state.
    #[command(after_help = LIST_EXAMPLES)]
    List {
        #[arg(long)]
        json: bool,
    },

    /// Show one tunnel in detail.
    #[command(after_help = INSPECT_EXAMPLES)]
    Inspect {
        name: String,
        #[arg(long)]
        json: bool,
    },

    /// Remove records whose socket is gone and that are not active.
    #[command(after_help = PRUNE_EXAMPLES)]
    Prune {
        /// Only list what would be removed.
        #[arg(long)]
        dry_run: bool,
    },

    /// Bring a tunnel up.
    #[command(after_help = WAKE_EXAMPLES)]
    Wake { name: String },

    /// Take a tunnel down. Its socket and record stay in place.
    #[command(after_help = SLEEP_EXAMPLES)]
    Sleep { name: String },

    /// Read-only access to stored tunnel records.
    #[command(after_help = DB_EXAMPLES)]
    Db {
        #[command(subcommand)]
        cmd: DbCommand,
    },

    /// Print daemon metrics in Prometheus text format.
    #[command(after_help = METRICS_EXAMPLES)]
    Metrics,

    /// Print a shell completion script to stdout.
    #[command(after_help = COMPLETIONS_EXAMPLES)]
    Completions { shell: ShellArg },
}

#[derive(Subcommand, Debug)]
pub enum DbCommand {
    /// Print one stored record as JSON.
    Get { name: String },
    /// Print all stored records as JSON.
    List,
    /// Report damaged entries. With --apply, back them up and delete the unreadable ones. Root only.
    Repair {
        #[arg(long)]
        apply: bool,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum ShellArg {
    Bash,
    Zsh,
    Fish,
}

#[derive(ValueEnum, Clone, Copy, Debug, Default)]
pub enum PolicyArg {
    Strict,
    /// Default: a new host is trusted on first use. A key that later changes is still refused.
    #[default]
    AcceptNew,
}

#[derive(Args, Debug)]
pub struct CreateArgs {
    /// Tunnel name: lowercase letters, digits and '-', at most 63 characters.
    pub name: String,

    /// Target SSH host, repeatable. Accepts HOST or HOST:PORT.
    #[arg(long = "host", required = true, value_name = "HOST")]
    pub hosts: Vec<String>,

    /// SSH user for every target.
    #[arg(long, default_value = "root", value_name = "USER")]
    pub user: String,

    /// Absolute path to the SSH private key. Defaults to ~/.ssh/id_ed25519 of the user running
    /// dockssh. The file must be owned by you (or be root's) and not readable by group or others.
    #[arg(long, value_name = "PATH")]
    pub key: Option<PathBuf>,

    /// Default SSH port for hosts given without a port.
    #[arg(long, default_value_t = 22, value_name = "PORT")]
    pub port: u16,

    /// Remote Docker socket.
    #[arg(long, default_value = "/var/run/docker.sock", value_name = "PATH")]
    pub remote_sock: String,

    /// Seconds with zero active streams before the SSH session closes.
    #[arg(long, default_value_t = 600, value_name = "SECS")]
    pub idle_ttl: u64,

    /// Maximum concurrent Docker streams on this tunnel.
    #[arg(long, default_value_t = 64, value_name = "N")]
    pub max_streams: u32,

    /// How unknown SSH host keys are handled.
    #[arg(long, value_enum, default_value_t = PolicyArg::AcceptNew)]
    pub host_key_policy: PolicyArg,

    /// Also create a Docker context with the tunnel's name.
    #[arg(long)]
    pub context: bool,

    /// Print only the unix:// URI, for scripts.
    #[arg(long)]
    pub print_uri: bool,

    /// Skip the reachability and Swarm checks, for offline provisioning.
    #[arg(long)]
    pub no_verify: bool,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    /// Every example in every subcommand's help must parse with the real
    /// flags, so the docs cannot drift from the CLI.
    #[test]
    fn help_examples_parse() {
        let root = Cli::command();
        let mut checked = 0;
        for sub in root.get_subcommands() {
            let help = sub.clone().render_long_help().to_string();
            let after = sub
                .get_after_help()
                .map(|s| s.to_string())
                .unwrap_or_default();
            for line in after.lines() {
                let line = line.trim();
                if let Some(rest) = line.strip_prefix("dockssh ") {
                    let argv: Vec<&str> = std::iter::once("dockssh")
                        .chain(rest.split_whitespace())
                        .collect();
                    if let Err(e) = Cli::try_parse_from(&argv) {
                        panic!(
                            "example `{line}` in `{}` does not parse: {e}\n{help}",
                            sub.get_name()
                        );
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked >= 15, "expected many examples, found {checked}");
    }

    #[test]
    fn every_subcommand_has_examples() {
        for sub in Cli::command().get_subcommands() {
            let after = sub
                .get_after_help()
                .map(|s| s.to_string())
                .unwrap_or_default();
            if sub.get_name() == "help" {
                continue;
            }
            assert!(
                after.contains("dockssh "),
                "subcommand `{}` has no examples",
                sub.get_name()
            );
        }
    }

    #[test]
    fn top_level_help_has_examples() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("Examples:"));
        assert!(help.contains("--server"));
    }

    #[test]
    fn version_is_available() {
        let v = Cli::command().get_version().map(|s| s.to_string());
        assert_eq!(v.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    }
}
