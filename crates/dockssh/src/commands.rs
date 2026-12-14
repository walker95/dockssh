//! CLI side: talks to the daemon over `ctl.sock` and maps results to output
//! and exit codes.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::CommandFactory;
use dockssh_core::{
    protocol::{
        Body, ErrorCode, Op, Request, Response, TunnelDetail, TunnelSummary, PROTOCOL_VERSION,
    },
    HostKeyPolicy, TargetHost, TunnelRecord,
};
use serde::de::DeserializeOwned;

use crate::{
    cli::{Cli, Command, CreateArgs, DbCommand, PolicyArg, ShellArg},
    docker,
};

pub const EXIT_OK: u8 = 0;
pub const EXIT_GENERIC: u8 = 1;
pub const EXIT_INVALID: u8 = 2;
pub const EXIT_UNREACHABLE: u8 = 3;
pub const EXIT_DENIED: u8 = 4;
pub const EXIT_TUNNEL_FAILED: u8 = 5;

#[derive(Debug)]
pub enum CallError {
    Unreachable(String),
    Remote { code: ErrorCode, message: String },
    Protocol(String),
}

/// Sends one request to the daemon and returns the response data.
pub fn call(run_dir: &Path, op: Op) -> Result<serde_json::Value, CallError> {
    let path = run_dir.join("ctl.sock");
    let mut stream = UnixStream::connect(&path).map_err(|e| {
        CallError::Unreachable(format!(
            "cannot reach dockssh daemon at {}: {e}",
            path.display()
        ))
    })?;

    let req = Request {
        version: PROTOCOL_VERSION,
        op,
    };
    let mut line = serde_json::to_string(&req).map_err(|e| CallError::Protocol(e.to_string()))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| CallError::Unreachable(format!("writing request: {e}")))?;

    let mut reply = String::new();
    BufReader::new(stream)
        .read_line(&mut reply)
        .map_err(|e| CallError::Unreachable(format!("reading reply: {e}")))?;
    let response: Response =
        serde_json::from_str(&reply).map_err(|e| CallError::Protocol(format!("bad reply: {e}")))?;
    match response.body {
        Body::Ok { data } => Ok(data),
        Body::Err { code, message } => Err(CallError::Remote { code, message }),
    }
}

fn from_data<T: DeserializeOwned>(v: serde_json::Value) -> Result<T, CallError> {
    serde_json::from_value(v).map_err(|e| CallError::Protocol(format!("unexpected reply: {e}")))
}

/// Prints the error and returns the matching exit code.
fn report(e: CallError) -> ExitCode {
    match e {
        CallError::Unreachable(m) => {
            eprintln!("error: {m}");
            ExitCode::from(EXIT_UNREACHABLE)
        }
        CallError::Protocol(m) => {
            eprintln!("error: protocol: {m}");
            ExitCode::from(EXIT_GENERIC)
        }
        CallError::Remote { code, message } => {
            eprintln!("error: {message}");
            ExitCode::from(match code {
                ErrorCode::InvalidInput => EXIT_INVALID,
                ErrorCode::PermissionDenied => EXIT_DENIED,
                ErrorCode::TunnelFailed => EXIT_TUNNEL_FAILED,
                _ => EXIT_GENERIC,
            })
        }
    }
}

pub fn run(run_dir: &Path, cmd: Command) -> ExitCode {
    match cmd {
        Command::Create(args) => create(run_dir, args),
        Command::Destroy { name, force } => destroy(run_dir, &name, force),
        Command::List { json } => list(run_dir, json),
        Command::Inspect { name, json } => inspect(run_dir, &name, json),
        Command::Prune { dry_run } => prune(run_dir, dry_run),
        Command::Wake { name } => state_change(run_dir, Op::Wake { name }),
        Command::Sleep { name } => state_change(run_dir, Op::Sleep { name }),
        Command::Db { cmd } => db(run_dir, cmd),
        Command::Completions { shell } => completions(shell),
        Command::Metrics => match call(run_dir, Op::Metrics).and_then(from_data::<String>) {
            Ok(text) => {
                print!("{text}");
                ExitCode::from(EXIT_OK)
            }
            Err(e) => report(e),
        },
    }
}

/// Parses `HOST` or `HOST:PORT`. A bare IPv6 address without a port is kept whole.
fn parse_target(spec: &str, default_port: u16, user: &str, key: &str) -> TargetHost {
    let (host, port) = match spec.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !h.contains(':') => match p.parse::<u16>() {
            Ok(port) => (h.to_string(), port),
            Err(_) => (spec.to_string(), default_port),
        },
        _ => (spec.to_string(), default_port),
    };
    TargetHost {
        host,
        port,
        user: user.to_string(),
        key_path: key.to_string(),
    }
}

/// The default key for the user running dockssh: `~/.ssh/id_ed25519` under `home`.
pub fn default_key_path(home: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    home.map(|h| PathBuf::from(h).join(".ssh").join("id_ed25519"))
}

fn create(run_dir: &Path, args: CreateArgs) -> ExitCode {
    let key_path = match args.key.clone() {
        Some(k) => k,
        None => match default_key_path(std::env::var_os("HOME").as_deref()) {
            Some(k) if k.exists() => k,
            Some(k) => {
                eprintln!(
                    "error: no --key given and {} does not exist; pass --key PATH",
                    k.display()
                );
                return ExitCode::from(EXIT_INVALID);
            }
            None => {
                eprintln!("error: no --key given and HOME is not set; pass --key PATH");
                return ExitCode::from(EXIT_INVALID);
            }
        },
    };
    let key = match std::path::absolute(&key_path) {
        Ok(p) => p.display().to_string(),
        Err(e) => {
            eprintln!("error: key path {}: {e}", key_path.display());
            return ExitCode::from(EXIT_INVALID);
        }
    };
    let record = TunnelRecord {
        name: args.name.clone(),
        target_hosts: args
            .hosts
            .iter()
            .map(|h| parse_target(h, args.port, &args.user, &key))
            .collect(),
        remote_sock: args.remote_sock.clone(),
        idle_ttl_secs: args.idle_ttl,
        max_streams: args.max_streams,
        host_key_policy: match args.host_key_policy {
            PolicyArg::Strict => HostKeyPolicy::Strict,
            PolicyArg::AcceptNew => HostKeyPolicy::AcceptNew,
        },
        owner_uid: 0,
        created_at: 0,
        updated_at: 0,
    };

    let detail: TunnelDetail = match call(
        run_dir,
        Op::Create {
            record,
            verify: !args.no_verify,
        },
    )
    .and_then(from_data)
    {
        Ok(d) => d,
        Err(e) => return report(e),
    };
    let uri = format!("unix://{}", detail.socket_path);

    if args.context {
        if let Err(e) = docker::context_create(&args.name, &uri) {
            // Roll back so no half-made tunnel is left behind.
            let _ = call(
                run_dir,
                Op::Destroy {
                    name: args.name.clone(),
                    force: true,
                },
            );
            eprintln!("error: docker context create failed, tunnel rolled back: {e}");
            return ExitCode::from(EXIT_GENERIC);
        }
    }

    if args.print_uri {
        println!("{uri}");
    } else {
        println!("created {} -> {}", args.name, detail.socket_path);
        if args.context {
            println!(
                "docker context: {} (docker --context {} ps)",
                args.name, args.name
            );
        } else {
            println!("use: DOCKER_HOST={uri} docker ps");
        }
    }
    ExitCode::from(EXIT_OK)
}

fn destroy(run_dir: &Path, name: &str, force: bool) -> ExitCode {
    // The name is passed to `docker context`, so it must be a valid tunnel name first.
    if let Err(e) = dockssh_core::validate_name(name) {
        eprintln!("error: {e}");
        return ExitCode::from(EXIT_INVALID);
    }
    let uri = format!(
        "unix://{}",
        run_dir
            .join("tunnels")
            .join(format!("{name}.sock"))
            .display()
    );
    // Only remove a docker context that points at this tunnel.
    let owns_context = docker::context_host(name).as_deref() == Some(uri.as_str());

    match call(
        run_dir,
        Op::Destroy {
            name: name.to_string(),
            force,
        },
    ) {
        Ok(_) => {
            if owns_context {
                if let Err(e) = docker::context_remove(name) {
                    eprintln!("warning: tunnel removed, but docker context {name} was not: {e}");
                }
            }
            println!("destroyed {name}");
            ExitCode::from(EXIT_OK)
        }
        Err(e) => report(e),
    }
}

fn list(run_dir: &Path, json: bool) -> ExitCode {
    let items: Vec<TunnelSummary> = match call(run_dir, Op::List).and_then(from_data) {
        Ok(v) => v,
        Err(e) => return report(e),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).unwrap_or_default()
        );
        return ExitCode::from(EXIT_OK);
    }
    if items.is_empty() {
        println!("no tunnels");
        return ExitCode::from(EXIT_OK);
    }
    println!("{:<24} {:<12} {:>5}  SOCKET", "NAME", "STATE", "HOSTS");
    for t in items {
        println!(
            "{:<24} {:<12} {:>5}  {}",
            t.name,
            state_label(t.state),
            t.hosts,
            t.socket_path
        );
    }
    ExitCode::from(EXIT_OK)
}

fn inspect(run_dir: &Path, name: &str, json: bool) -> ExitCode {
    let d: TunnelDetail = match call(
        run_dir,
        Op::Inspect {
            name: name.to_string(),
        },
    )
    .and_then(from_data)
    {
        Ok(v) => v,
        Err(e) => return report(e),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&d).unwrap_or_default());
        return ExitCode::from(EXIT_OK);
    }
    println!("name:            {}", d.record.name);
    println!("state:           {}", state_label(d.state));
    println!("socket:          {}", d.socket_path);
    println!("remote socket:   {}", d.record.remote_sock);
    println!("idle ttl:        {}s", d.record.idle_ttl_secs);
    println!("max streams:     {}", d.record.max_streams);
    println!("active streams:  {}", d.active_streams);
    println!(
        "active host:     {}",
        d.active_host.as_deref().unwrap_or("none")
    );
    println!(
        "reconnects:      {}  failovers: {}",
        d.reconnects, d.failovers
    );
    for h in &d.hosts {
        let rtt = h
            .rtt_ms
            .map(|ms| format!("{ms} ms"))
            .unwrap_or_else(|| "-".into());
        let health = if h.healthy { "healthy" } else { "cooldown" };
        let version = h.server_version.as_deref().unwrap_or("?");
        let role = h.swarm_role.as_deref().unwrap_or("?");
        println!(
            "host:            {}  rtt {}  {}  docker {}  role {}",
            h.target, rtt, health, version, role
        );
        if let Some(e) = &h.last_error {
            println!("                 last error: {e}");
        }
    }
    println!("host key policy: {:?}", d.record.host_key_policy);
    for t in &d.record.target_hosts {
        println!("target:          {}@{}:{}", t.user, t.host, t.port);
    }
    if let Some(e) = d.last_error {
        println!("last error:      {e}");
    }
    ExitCode::from(EXIT_OK)
}

fn prune(run_dir: &Path, dry_run: bool) -> ExitCode {
    let data = match call(run_dir, Op::Prune { dry_run }) {
        Ok(v) => v,
        Err(e) => return report(e),
    };
    let candidates: Vec<String> = data["candidates"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if candidates.is_empty() {
        println!("nothing to prune");
    } else {
        let verb = if dry_run { "would remove" } else { "removed" };
        for c in candidates {
            println!("{verb} {c}");
        }
    }
    ExitCode::from(EXIT_OK)
}

fn state_change(run_dir: &Path, op: Op) -> ExitCode {
    match call(run_dir, op).and_then(from_data::<TunnelDetail>) {
        Ok(d) => {
            println!("{} is {}", d.record.name, state_label(d.state));
            ExitCode::from(EXIT_OK)
        }
        Err(e) => report(e),
    }
}

fn db(run_dir: &Path, cmd: DbCommand) -> ExitCode {
    let op = match cmd {
        DbCommand::Get { name } => Op::DbGet { name },
        DbCommand::List => Op::DbList,
        DbCommand::Repair { apply } => Op::DbRepair { apply },
    };
    match call(run_dir, op) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            ExitCode::from(EXIT_OK)
        }
        Err(e) => report(e),
    }
}

fn completions(shell: ShellArg) -> ExitCode {
    let shell = match shell {
        ShellArg::Bash => clap_complete::Shell::Bash,
        ShellArg::Zsh => clap_complete::Shell::Zsh,
        ShellArg::Fish => clap_complete::Shell::Fish,
    };
    let mut cmd = Cli::command();
    let mut out = std::io::stdout();
    clap_complete::generate(shell, &mut cmd, "dockssh", &mut out);
    let _ = out.flush();
    ExitCode::from(EXIT_OK)
}

fn state_label(s: dockssh_core::TunnelState) -> &'static str {
    use dockssh_core::TunnelState::*;
    match s {
        Idle => "idle",
        Connecting => "connecting",
        Active => "active",
        Draining => "draining",
        Backoff => "backoff",
        Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_key_is_id_ed25519_under_home() {
        let home = std::ffi::OsStr::new("/home/ci");
        assert_eq!(
            default_key_path(Some(home)),
            Some(PathBuf::from("/home/ci/.ssh/id_ed25519"))
        );
        assert_eq!(default_key_path(None), None);
    }
}
