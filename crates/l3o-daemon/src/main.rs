//! `l3od` — the L3O Audio engine daemon.
//!
//! Long-lived headless process: owns the mixer engine and exposes a
//! user-session Unix socket for local control. No network listener, no
//! elevated privileges, no client required.
//!
//! Startup order matters: bind the control socket first (a stale or foreign
//! daemon is reported before touching audio), then create the PipeWire sinks
//! (tolerant: without PipeWire the mixer still runs), then serve. The engine
//! starts on `EngineStart` — sent by the GUI when it launched this daemon, or
//! by `l3o daemon start`.
//!
//! Flags: `-v/--verbose` sets a project-only debug filter; `--block-frames
//! 128|256` overrides the config for this process. Logs go to stderr.


use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use l3o_daemon::config::DataDirs;
use l3o_daemon::daemon::Daemon;
use l3o_daemon::server;

/// `--verbose` / `-v`: debug for the daemon's own crates, `warn` for the rest
/// so a debug run is readable. `l3od` is the binary target (its own `main`
/// logs), `l3o_daemon` the library.
const VERBOSE_FILTER: &str =
    "l3od=debug,l3o_daemon=debug,l3o_io=debug,l3o_engine=debug,l3o_core=debug,l3o_pw=debug,warn";

fn verbose() -> bool {
    std::env::args()
        .skip(1)
        .any(|arg| arg == "--verbose" || arg == "-v")
}

/// Optional command-line block-size override: `--block-frames 256`.
fn block_frames_override() -> Option<usize> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--block-frames" {
            if let Some(value) = args.next() {
                match value.parse::<usize>() {
                    Ok(n @ (128 | 256)) => return Some(n),
                    _ => {
                        eprintln!("error: --block-frames must be 128 or 256");
                        std::process::exit(2);
                    }
                }
            }
            eprintln!("error: --block-frames requires a value (128 or 256)");
            std::process::exit(2);
        }
    }
    None
}

fn main() -> ExitCode {
    let filter = if verbose() {
        tracing_subscriber::EnvFilter::new(VERBOSE_FILTER)
    } else {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    };
    // stderr keeps logs separate from any stdout a caller may parse.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    tracing::debug!(pid = std::process::id(), "l3od starting");

    let path = server::socket_path();
    let listener = match server::bind(&path) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!(
                "error: cannot bind control socket {}: {err}",
                path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(socket = %path.display(), "l3od listening");

    // The per-bus PipeWire sinks (L3O Game, L3O Chat, …) are what applications
    // select as their output. Tolerant: without PipeWire the mixer still runs.
    #[cfg(target_os = "linux")]
    let daemon = {
        let mut daemon = Daemon::load(block_frames_override(), DataDirs::from_env());
        daemon.start_pipewire();
        daemon
    };
    #[cfg(not(target_os = "linux"))]
    let daemon = Daemon::load(block_frames_override(), DataDirs::from_env());
    let daemon = Arc::new(Mutex::new(daemon));
    server::serve(listener, daemon)
}
