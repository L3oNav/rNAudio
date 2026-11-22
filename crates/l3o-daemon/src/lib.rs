//! `l3od` library: the daemon state machine, the versioned local IPC
//! protocol, its Unix socket server, the persistent client, and the
//! configuration/preset storage. The binary in `main.rs` is a thin shell
//! over this so the CLI and GUI can share the protocol and tests can drive
//! the server in-process.

pub mod client;
pub mod config;
pub mod daemon;
pub mod ipc;
pub mod presets;
pub mod server;
