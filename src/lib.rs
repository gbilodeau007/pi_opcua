//! PI_OPCUA: an OPC UA server (simulated PLC) and client for testing PLC
//! communications, and the OPC UA base for RhubarbPi Studio.
//!
//! - [`plc_types`]: PLC data types (Bool, Int, DInt, Real, ...) and their OPC UA
//!   mapping.
//! - [`config`]: the server's TOML configuration (endpoints, users, tags).
//! - [`server`]: the server built from that configuration.
//! - [`provider`]: the server showing a real program's tags (RhubarbPi runtime).
//! - [`client`]: connect, browse, read, write and subscribe.

pub mod client;
pub mod config;
pub mod plc_types;
pub mod provider;
pub mod server;

/// The OPC UA stack, re-exported so users of this crate use the same version.
pub use opcua;

/// Namespace URI the server uses for its tags unless configured otherwise.
pub const DEFAULT_NAMESPACE_URI: &str = "urn:rhubarbpi:pi_opcua:plc";
