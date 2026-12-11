//! Domain model for dockssh: tunnel records, validation rules, the tunnel
//! state machine and the control protocol spoken over `ctl.sock`.
//!
//! Nothing in this crate performs I/O.

pub mod protocol;
pub mod record;
pub mod selection;
pub mod state;
pub mod validate;

pub use protocol::{ErrorCode, Op, Request, Response, PROTOCOL_VERSION};
pub use record::{HostKeyPolicy, TargetHost, TunnelRecord};
pub use state::{transition, Event, TransitionError, TunnelState};
pub use validate::{validate_name, validate_record, ValidationError};
