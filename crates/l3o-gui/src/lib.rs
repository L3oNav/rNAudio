//! GUI library: model, i18n, IPC actor and the iced layer; `main.rs` only
//! opens the window.
//!
//! # Layers
//!
//! - `model::GuiModel`: pure state (connection, status, buses, presets,
//!   config, selected tab and channel panel) and the event/request mapping.
//!   Testable without iced.
//! - `actor`: owns the socket. One worker thread connects, reconnects with
//!   backoff, subscribes to pushes and forwards requests. `ensure_daemon`
//!   probes with a real `Status` request, stops a wedged own daemon and spawns
//!   `l3od` in its own process group.
//! - `app::L3oApp`: iced `update`/`view`. Decisions live in the model or the
//!   daemon; the view only draws and sends messages.
//! - `i18n`: key constants with EN/ES tables; tests assert parity.
//!
//! Mixer layout: six equal-width strips (Master + Game/Chat/Media/Aux/Mic),
//! height-filling faders, per-channel gear panel; icons are embedded SVGs.


pub mod actor;
pub mod app;
pub mod i18n;
pub mod model;
