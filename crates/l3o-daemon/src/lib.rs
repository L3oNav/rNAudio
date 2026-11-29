//! `l3od` library: the daemon state machine, the versioned local IPC
//! protocol, its Unix socket server, the persistent client, and the
//! configuration/preset storage. `main.rs` is a thin shell over this, so the
//! CLI and GUI share the protocol and tests can drive the server in-process.
//!
//! # How it is built
//!
//! - `daemon::Daemon` is the single owner of mixer state: preset, config,
//!   engine run handle, control sender, panic/hear-stream flags and (Linux)
//!   the PipeWire session. It never touches audio directly; the engine gets
//!   controls over a bounded queue.
//! - `server::serve` accepts one connection per thread behind an
//!   `Arc<Mutex<Daemon>>`. Each request is validated before it reaches the
//!   daemon and gets exactly one response; a `Subscribe` connection also gets
//!   push frames. `Shutdown` stops the engine, deletes the sinks, removes the
//!   socket and exits.
//! - `ipc` is JSON-lines v2 with bounded frames; `client` is the persistent
//!   GUI connection; the CLI uses one-shot requests.
//! - `config` is TOML with a schema version and patch semantics (absent vs
//!   `null` vs value); `presets` are JSON files written atomically, by the
//!   daemon only.
//!
//! Engine start reads `system_capture`, `mic_output` and the per-bus output
//! map; changing either flag restarts a running engine.


pub mod client;
pub mod config;
pub mod daemon;
pub mod ipc;
pub mod presets;
pub mod server;
