//! Thin wrappers around the `docker context` CLI. The binary is taken from
//! `DOCKSSH_DOCKER_BIN` when set, which the tests use to substitute a fake.

use std::{env, process::Command};

fn bin() -> String {
    env::var("DOCKSSH_DOCKER_BIN").unwrap_or_else(|_| "docker".to_string())
}

fn run(args: &[&str]) -> Result<String, String> {
    let out = Command::new(bin())
        .args(args)
        .output()
        .map_err(|e| format!("cannot run docker: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn context_create(name: &str, uri: &str) -> Result<(), String> {
    run(&[
        "context",
        "create",
        name,
        "--docker",
        &format!("host={uri}"),
    ])
    .map(|_| ())
}

/// The endpoint host of an existing context, or `None` if it does not exist.
pub fn context_host(name: &str) -> Option<String> {
    run(&[
        "context",
        "inspect",
        name,
        "--format",
        "{{.Endpoints.docker.Host}}",
    ])
    .ok()
}

pub fn context_remove(name: &str) -> Result<(), String> {
    run(&["context", "rm", "-f", name]).map(|_| ())
}
