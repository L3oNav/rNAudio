# GUI: accessibility, E2E strategy, and known limitations

`l3o-gui` is a thin iced client over the daemon's local socket. The daemon
owns the engine, so closing the GUI window — or the whole GUI process —
never interrupts audio. This document records what P4.5 promises, how it is
verified, and where the limits are.

## Mixer layout

The mixer body is [`plan-sonar-routing.md`](plan-sonar-routing.md) Phase 0:
six equal-width full-height columns (`MASTER | GAME | CHAT | MEDIA | AUX |
MIC`). Each column has a 64 px header (SVG glyph, accent-colored uppercase
name, gear), a truncated device label, a full-height fader (4 px rail in a
24 px hit area, white handle) and a 56 px footer mute button. The gear opens a
one-line channel panel with the output-device picker, the Monitor/Stream sends
and an "Effects" shortcut into the rack. `System` only appears when
`system_capture` is enabled, and the Settings tab exposes that flag plus the
`L3O Microphone` toggle; both restart a running engine because capture sources
are opened at start.

## Process model

Opening the app is enough to have a working mixer:

1. On boot the GUI asks `$XDG_RUNTIME_DIR/l3o/control.sock` for `Status`.
   A bare connect is not enough — a wedged daemon accepts and closes — so
   only a parsed `Status` reply counts as "running".
2. If no daemon answers, a socket still held by our own `l3od` is stopped
   (SIGTERM, then SIGKILL), and `l3od` is launched. The binary is
   `$L3O_DAEMON` if set, otherwise the `l3od` sitting next to the GUI
   executable or in one of its two parent directories (`cargo run` keeps both
   in `target/<profile>/`; examples live one level deeper), otherwise `l3od`
   from `PATH`. Build it with `cargo build -p l3o-daemon --bins` — the GUI
   logs a hint when the binary is missing.
3. A foreign process holding the socket is never signalled: the GUI warns and
   leaves it alone.
4. The first successful connection fetches config and presets. If the GUI was
   the one that started the daemon, it also sends `EngineStart`; a daemon that
   was already running keeps whatever engine state its user chose, including a
   deliberate stop.
5. If the launch fails (binary missing, daemon cannot bind) the reason is
   logged and shown in the reconciliation banner instead of being swallowed.

The daemon is spawned detached on purpose — its own process group, inherited
stderr — because it owns the engine: Ctrl-C in the launching terminal or
closing the window/terminal must not take the audio down. Close the GUI to
free the screen and the audio keeps rendering; reopen it and the same daemon
is reused.
`server::bind` refuses a socket that another daemon is already serving, so
launching the GUI twice can never end up with two engines writing to the same
output.

## Accessibility

Keyboard operability (works today, tested in `crates/l3o-gui/src/model.rs`):

| Shortcut | Action                                       |
| -------- | -------------------------------------------- |
| `1`–`4`  | Switch Mixer / Rack / Presets / Settings     |
| `Ctrl+H` | Toggle "hear the stream"                     |
| `Ctrl+P` | Toggle global panic (`Panic` / `PanicClear`) |

All shortcuts are pure model transitions (`model::shortcut_for` /
`GuiModel::apply_shortcut`) with unit tests. The iced layer subscribes via
`keyboard::listen()`, which only delivers key presses no widget consumed —
so typing in preset names or device fields never triggers audio actions.
Key-repeat events are ignored, so holding `Ctrl+P` cannot oscillate panic.
Unlike the egui build, `Ctrl+H`/`Ctrl+P` still fire while a text field has
focus (the widget does not consume them); they produce no text, so this is
harmless and keeps the panic shortcut truly global. Everything reachable by
shortcut is also reachable by pointer; tab order follows widget declaration
order.

Focus and contrast: iced renders a visible focus indicator on the focused
widget in both themes. The dark theme (default) and light theme are iced's
standard palettes, which pass common contrast heuristics for large UI text;
a formal WCAG contrast review of every control color is still an open QA
task for the release checklist.

Screen readers: iced's native backend has no screen-reader accessibility
tree (no ATK/IA2/NSAccessibility bridge). Keyboard navigation works fully,
but this GUI is not screen-reader operable on any platform today. That is a
documented platform limitation of the chosen toolkit, not a bug; if screen
reader support becomes a release requirement, the options are an
accessibility overlay or a second UI frontend — both are v2-scale decisions.

## Meters and frame rate

Meter pushes arrive over the subscribed connection at up to 60 Hz (default
30 Hz, capped by the daemon's `meter_push_rate_hz`). iced renders
event-driven: each meter push arrives as a subscription message and triggers
exactly one re-render, so meters animate at the push rate by construction
and never faster — they cannot violate the audio callback budget because
all metering data is produced outside the callback (atomic telemetry
reads). Verifying "30–60 fps on reference hardware without callback
violations" is a hardware QA entry recorded in the release matrix, not a CI
test: CI is headless and callback budgets are asserted separately by the
`no_alloc` and `ramp` suites.

## E2E coverage and strategy

Fully automated in CI today:

- **Streamer matrix** (`crates/l3o-engine/tests/streamer_matrix.rs`): every
  matrix row — independent send volumes/mutes per mix, per-mix master mutes,
  hear-the-stream tap + restore, mic-to-stream-only without monitor echo,
  panic silence within the ramp budget (ramped, not jumped) — through the
  real control queue to observable mix content, at both 128 and 256 frames.
- **Panic policy** (`l3o-daemon`): sticky flag, mutating requests rejected
  while panicked, engine restart re-asserts panic, `PanicClear` restores the
  last master verbatim. A stale UI snapshot cannot unmute a panicked system.
- **Rejection reconciliation** (`l3o-gui` model tests): a rejected op keeps
  prior state and surfaces a banner; the daemon stays authoritative.
- **Daemon/client recovery**: connection loss escalates a retry counter in
  the model and a fresh status reconnects (`model.rs`); the background actor
  reconnects with capped backoff (`actor.rs`).
- **GUI closure**: `server::tests::client_disconnect_leaves_daemon_state_untouched`
  — a client disconnecting mid-session changes nothing the daemon owns.
- **Malformed presets/config**: corrupt files, invalid rules, oversized or
  non-finite values are rejected without mutation (`presets.rs`,
  `config.rs`, daemon tests).
- **IPC robustness**: garbage, oversize, slowloris, and wrong-version frames
  never panic or mutate state (`server.rs`).

Recorded manually for the release matrix (cannot run in headless CI):

- **mixer → DSP → app routing → OBS** end-to-end with real hardware and OBS.
  The routing half works today (apps select a `L3O …` sink; per-bus capture
  feeds the mixer), but the OBS leg has no playback stream yet, so `L3O Stream`
  captures silence. That remains manual-only until the Stream sink gets its
  playback stream.
- **GUI close/reopen without an audible gap** with a running engine on
  reference hardware (by construction the daemon keeps rendering; the manual
  run proves it on real devices).

## Known limitations

- Per-bus physical outputs: Settings can route each bus to its own device. A
  bus with a non-Monitor device leaves the Monitor mix (its Stream send still
  applies, and panic silences it through the monitor master). Applying a change
  restarts the engine, so the audio drops for the device-open time. The extra
  device streams ring-buffer into the render clock; on raw ALSA `hw:` devices
  their clock is independent, so drift surfaces as counted underruns/overruns
  rather than being resampled away. Per-bus outputs are _destinations_ and are
  independent of the virtual sinks: apps pick a `L3O …` sink as their output,
  and the daemon captures it.

- Per-effect bypass state is not echoed back in `StatusReport`; the rack
  shows chain structure and applies bypass/reorder optimistically, with
  rejection surfaced via the reconciliation banner.
- No master-mix clip indicators yet (bus meters only); master metering needs
  an engine telemetry addition.
- Tray icon and global hotkey registration are not implemented; shortcut
  bindings are stored in config but only in-app shortcuts work today.
- Screen-reader support: none (iced platform limit, see above).
