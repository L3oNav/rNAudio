//! `l3o-gui` — the L3O Audio desktop GUI. A thin iced client over the
//! daemon's local socket: closing the window never touches audio, because
//! the engine lives in `l3od`.

use std::process::ExitCode;

use l3o_gui::app::L3oApp;
use l3o_gui::i18n::{self, keys};

fn main() -> ExitCode {
    let filter = if std::env::args().any(|a| a == "--verbose") {
        "debug"
    } else {
        "warn"
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter)),
        )
        .init();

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
