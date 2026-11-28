//! Diagnostic: runs the GUI's daemon bootstrap (health probe, stopping a
//! wedged daemon, spawning one) and reports the result, without a window.
//!
//! ```sh
//! cargo run -p l3o-gui --example daemon_check
//! ```

use std::process::ExitCode;

use l3o_gui::actor::{DaemonStart, ensure_daemon, set_verbose};

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_writer(std::io::stderr)
        .init();
    set_verbose(true);

    match ensure_daemon() {
        DaemonStart::AlreadyRunning => {
            println!("daemon: already running and answering");
            ExitCode::SUCCESS
        }
        DaemonStart::Started => {
            println!("daemon: started and answering");
            ExitCode::SUCCESS
        }
        DaemonStart::Failed(error) => {
            eprintln!("daemon: failed: {error}");
            ExitCode::FAILURE
        }
    }
}
