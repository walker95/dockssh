//! Control protocol spoken over `ctl.sock`: one JSON object per line, one
//! request and one response per connection.

use serde::{Deserialize, Serialize};

use crate::record::TunnelRecord;
use crate::state::TunnelState;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    #[serde(flatten)]
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// `verify` asks the daemon to reach each target and run the Swarm check
    /// before the tunnel is stored.
    Create {
        record: TunnelRecord,
        #[serde(default = "default_verify")]
        verify: bool,
    },
    Destroy {
        name: String,
        force: bool,
    },
    List,
    Inspect {
        name: String,
    },
    Prune {
        dry_run: bool,
    },
    Wake {
        name: String,
    },
    Sleep {
        name: String,
    },
    DbGet {
        name: String,
    },
    DbList,
    /// Scan the state database. Without `apply` only reports. With `apply`, backs up and deletes unreadable records. Root only.
    DbRepair {
        apply: bool,
    },
    /// Prometheus text exposition of the daemon's counters and tunnel gauges.
    Metrics,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    #[serde(flatten)]
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Body {
    Ok { data: serde_json::Value },
    Err { code: ErrorCode, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidInput,
    NotFound,
    AlreadyExists,
    PermissionDenied,
    Busy,
    Conflict,
    UnsupportedVersion,
    Internal,
    /// The tunnel exists but is in the `Failed` state (exit code 5).
    TunnelFailed,
}

fn default_verify() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelSummary {
    pub name: String,
    pub state: TunnelState,
    pub socket_path: String,
    pub hosts: usize,
    pub active_streams: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelDetail {
    pub record: TunnelRecord,
    pub state: TunnelState,
    pub socket_path: String,
    pub active_streams: u32,
    pub last_error: Option<String>,
    /// Target currently carrying the SSH session, as `user@host:port`.
    #[serde(default)]
    pub active_host: Option<String>,
    #[serde(default)]
    pub hosts: Vec<HostStatus>,
    /// Session re-established after it dropped.
    #[serde(default)]
    pub reconnects: u64,
    /// Active host changed because the previous one failed.
    #[serde(default)]
    pub failovers: u64,
    /// Active host changed because another host was consistently faster.
    #[serde(default)]
    pub switches: u64,
    /// Conditions an operator should look at, such as hosts reporting different Docker versions.
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStatus {
    pub target: String,
    pub rtt_ms: Option<u64>,
    pub healthy: bool,
    pub server_version: Option<String>,
    pub node_id: Option<String>,
    pub last_error: Option<String>,
    /// `standalone`, `manager`, or `worker`, from the host's last `/info`.
    #[serde(default)]
    pub swarm_role: Option<String>,
}

impl Response {
    pub fn ok(data: impl Serialize) -> Self {
        Response {
            version: PROTOCOL_VERSION,
            body: Body::Ok {
                data: serde_json::to_value(data).unwrap_or(serde_json::Value::Null),
            },
        }
    }

    pub fn err(code: ErrorCode, message: impl Into<String>) -> Self {
        Response {
            version: PROTOCOL_VERSION,
            body: Body::Err {
                code,
                message: message.into(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{HostKeyPolicy, TargetHost};

    fn rec() -> TunnelRecord {
        TunnelRecord {
            name: "ci".into(),
            target_hosts: vec![TargetHost {
                host: "10.0.0.1".into(),
                port: 22,
                user: "root".into(),
                key_path: "/k".into(),
            }],
            remote_sock: "/var/run/docker.sock".into(),
            idle_ttl_secs: 600,
            max_streams: 64,
            host_key_policy: HostKeyPolicy::Strict,
            owner_uid: 0,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn request_round_trips_for_every_op() {
        let ops = vec![
            Op::Create {
                record: rec(),
                verify: true,
            },
            Op::Destroy {
                name: "ci".into(),
                force: true,
            },
            Op::List,
            Op::Inspect { name: "ci".into() },
            Op::Prune { dry_run: false },
            Op::Wake { name: "ci".into() },
            Op::Sleep { name: "ci".into() },
            Op::DbGet { name: "ci".into() },
            Op::DbList,
            Op::DbRepair { apply: true },
            Op::Metrics,
        ];
        for op in ops {
            let req = Request {
                version: PROTOCOL_VERSION,
                op,
            };
            let text = serde_json::to_string(&req).unwrap();
            let back: Request = serde_json::from_str(&text).unwrap();
            assert_eq!(back, req, "round trip failed for {text}");
        }
    }

    #[test]
    fn wire_format_is_flat_and_tagged() {
        let req = Request {
            version: 1,
            op: Op::Destroy {
                name: "ci".into(),
                force: false,
            },
        };
        let v: serde_json::Value = serde_json::to_value(&req).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["op"], "destroy");
        assert_eq!(v["name"], "ci");
        assert_eq!(v["force"], false);
    }

    #[test]
    fn error_response_shape() {
        let r = Response::err(ErrorCode::NotFound, "no tunnel");
        let v: serde_json::Value = serde_json::to_value(&r).unwrap();
        assert_eq!(v["status"], "err");
        assert_eq!(v["code"], "not_found");
        assert_eq!(v["message"], "no tunnel");
    }
}
