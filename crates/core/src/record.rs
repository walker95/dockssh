use serde::{Deserialize, Serialize};

/// One SSH target. A tunnel may have several (for example all Swarm managers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetHost {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_path: String,
}

/// How the daemon treats an unknown SSH host key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostKeyPolicy {
    /// Only keys already present in `known_hosts` are accepted.
    #[default]
    Strict,
    /// Record the first key seen, then behave like `Strict`.
    AcceptNew,
}

/// Persisted tunnel definition (one row in `redb`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelRecord {
    pub name: String,
    pub target_hosts: Vec<TargetHost>,
    pub remote_sock: String,
    pub idle_ttl_secs: u64,
    pub max_streams: u32,
    pub host_key_policy: HostKeyPolicy,
    /// Uid of the client that created the tunnel, set by the daemon from the peer credentials.
    /// Its SSH key must be owned by this uid, unless it is root.
    #[serde(default)]
    pub owner_uid: u32,
    pub created_at: u64,
    pub updated_at: u64,
}
