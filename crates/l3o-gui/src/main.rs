//! `l3o-gui` — desktop GUI entry point. Thin shell: logging, window settings
//! (960x600, minimum 780x480) and the iced runtime around
//! `l3o_gui::app::L3oApp`. Audio lives in `l3od`, so closing the window never
//! stops the mixer.
//!
//! `-v/--verbose` enables debug for this project's crates only (wgpu, winit
//! and naga stay at `warn`) and is forwarded to the daemon it spawns.


use std::process::ExitCode;

use l3o_gui::app::L3oApp;
use l3o_gui::i18n::{self, keys};

/// Debug filter: our crates at `debug`, everything else at `warn`.
///
/// A bare `debug` directive makes wgpu, naga and winit flood the terminal and
/// buries the lines that matter. `RUST_LOG` still wins for fine-grained work
/// (e.g. `RUST_LOG=l3o_gui=trace`); `--verbose` is what overrides it.
const VERBOSE_FILTER: &str =
    "l3o_gui=debug,l3o_daemon=debug,l3o_io=debug,l3o_engine=debug,l3o_core=debug,l3o_pw=debug,warn";
const DEFAULT_FILTER: &str = "warn";

fn main() -> ExitCode {
    let verbose = std::env::args().any(|arg| arg == "--verbose" || arg == "-v");
    let filter = if verbose {
        tracing_subscriber::EnvFilter::new(VERBOSE_FILTER)
    } else {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_FILTER))
    };
    // Logs go to stderr so they never mix with anything a caller pipes from
    // stdout, and stay visible in the terminal that launched the app.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    l3o_gui::actor::set_verbose(verbose);
    tracing::debug!(verbose, "starting l3o-gui");

    match iced::application(L3oApp::new, L3oApp::update, L3oApp::view)
        .title(i18n::t("en", keys::APP_TITLE))
        // The mixer needs ~780 px for six strips; below that the layout would
        // be clipped (the body only scrolls vertically).
        .window(iced::window::Settings {
            size: iced::Size::new(960.0, 600.0),
            min_size: Some(iced::Size::new(780.0, 480.0)),
            ..Default::default()
        })
        .subscription(L3oApp::subscription)
        .theme(L3oApp::theme)
        .run()
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: GUI exited abnormally: {err}");
            ExitCode::FAILURE
        }
    }
}
