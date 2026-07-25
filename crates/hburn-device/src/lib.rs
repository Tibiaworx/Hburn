//! Machine communication for Hburn.
//!
//! Three layers, each independently testable:
//!
//! - [`transport`] — bytes in and out. Serial today; telnet and WebSocket for
//!   FluidNC later. [`transport::MockTransport`] emulates a GRBL board so the
//!   entire streaming layer can be tested without hardware.
//! - [`dialect`] — firmware-specific parsing of status reports, responses and
//!   settings. GRBL 1.1 today; grblHAL and FluidNC in M4.
//! - [`status`] — the parsed machine state shared with the UI.
//!
//! # Safety
//!
//! This crate drives a device that can start a fire. Two rules follow from
//! that and are enforced here rather than left to the UI:
//!
//! - An `ALARM` state locks out G-code until the operator explicitly clears it.
//!   Nothing in this crate auto-unlocks.
//! - Real-time control characters (hold, reset) bypass the send queue entirely,
//!   so a stop request is never stuck behind buffered motion.

pub mod dialect;
pub mod status;
pub mod stream;
pub mod transport;

pub use dialect::{Dialect, Grbl11, Response};
pub use status::{MachineState, MachineStatus, Position};
pub use stream::{JobFailure, JobProgress, JobState, JobStreamer};
pub use transport::{
    MockFaults, MockTransport, SerialTransport, Transport, TransportError, list_ports,
};

/// Errors surfaced by this crate.
#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("transport: {0}")]
    Transport(#[from] TransportError),
    #[error("could not parse {kind} from firmware: {raw:?}")]
    Parse { kind: &'static str, raw: String },
}

/// Result alias for device operations.
pub type Result<T> = std::result::Result<T, DeviceError>;
