//! `l3o-gui` — the L3O Audio desktop GUI. A thin egui client over the
//! daemon's local socket: closing the window never touches audio, because
//! the engine lives in `l3od`.

use std::process::ExitCode;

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

    let actor = l3o_gui::actor::spawn();
    let app = l3o_gui::app::L3oApp::new(actor);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(l3o_gui::i18n::t("en", l3o_gui::i18n::keys::APP_TITLE))
            .with_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    match eframe::run_native(
        l3o_gui::i18n::t("en", l3o_gui::i18n::keys::APP_TITLE),
        options,
        Box::new(|_cc| Ok(Box::new(app))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: GUI exited abnormally: {err}");
            ExitCode::FAILURE
        }
    }
}
