# L3O Audio — Build & Use Guide

This guide gets you from a fresh checkout to a running mixer: build the
workspace, verify your audio stack, drive the daemon and GUI, and run the
quality gates. For product scope and the roadmap see `../master.md`; for
per-subsystem engineering detail see `dsp.md`, `routing.md`, `rt-design.md`,
`gui.md`, and `phase1-qa.md`.

Status at a glance: M0–M2 code-complete, M4 (Streamer Mode + GUI)
implemented, M3 (PipeWire routing) partially implemented: the virtual sinks,
per-bus monitor capture and per-bus physical outputs work, while automatic
per-app rules (moving streams between sinks) are still pending. Linux is the
primary platform; macOS/Windows backends are planned (M6/M7).

---

## 1. What you are building

L3O Audio is a cross-platform audio mixer / DSP suite in Rust:

- **Buses**: `Game`, `Chat`, `Media`, `Aux`, `Mic`, `System` — each with its
  own gain, mute, and effect chain.
- **Two mixes (Streamer Mode)**: every bus sends independently to a
  **Monitor** mix (your headphones) and a **Stream** mix (your audience/OBS),
  each with its own master gain/mute.
- **DSP**: parametric EQ (with HP/LP), compressor, gate, lookahead limiter,
  de-esser, pan/balance/width, BS.1770 loudness analysis. The Mic bus ships
  with the MVP chain: gate → EQ → compressor → de-esser → limiter.
- **Architecture**: a headless daemon (`l3od`) owns the real-time engine and
  exposes a local Unix socket; the CLI (`l3o`) and the iced GUI (`l3o-gui`)
  are thin clients over it. Closing the GUI never interrupts audio.

Signal flow:

```
Apps ─► Bus Game  ─► [effects] ─► ┬─ send Monitor ─┐
Apps ─► Bus Chat  ─► [effects] ─► ├─ send Stream  ─┤
Apps ─► Bus Media ─► [effects] ─► │                ├─► Master Monitor ─► headphones
Apps ─► Bus Aux   ─► [effects] ─► │                └─► Master Stream  ─► "L3O Stream" ─► OBS
Mic  ─► Bus Mic   ─► [effects] ─► ┘
```

---

## 2. Prerequisites

- Rust **1.85+** (edition 2024 workspace, `rust-toolchain.toml` may pin one).
- **Linux** (primary): PipeWire + ALSA development headers, `pkg-config`,
  `clang`.
- **macOS**: Xcode command line tools (CoreAudio).
- **Windows**: MSVC toolchain + Windows SDK.
- **Nix** is optional but is the supported dev path on NixOS (provides the
  whole toolchain plus `cargo-deny`).

Native packages without Nix:

```sh
# Debian/Ubuntu
sudo apt install pkg-config clang libclang-dev libpipewire-0.3-dev libasound2-dev
# Fedora
sudo dnf install pkgconf-pkg-config clang clang-devel pipewire-devel alsa-lib-devel
# Arch
sudo pacman -S pkgconf clang pipewire alsa-lib
```

---

## 3. Building

### With Nix (recommended on NixOS)

```sh
nix develop                                  # enter the dev shell
cargo build --workspace                      # debug build of all crates
```

Notes:

- Flakes only see files known to Git. If `nix develop` complains that the
  tree is dirty, stage new files first (`git add flake.nix` or
  `git add -N flake.nix`).
- Update the pinned nixpkgs with `nix flake update` after which
  `cargo xtask check` must still pass.

### Without Nix

```sh
cargo build --workspace
```

### Release build

```sh
cargo build --release -p l3o-cli -p l3o-daemon
```

Binaries: `target/release/l3o` (CLI), `target/release/l3od` (daemon), and
`target/release/l3o-gui` (GUI).

### Workspace layout

| Crate                   | Role                                                                                 |
| ----------------------- | ------------------------------------------------------------------------------------ |
| `l3o-core`              | Domain model: `Bus`, `BusId`, `Send`, `MixId`, `Preset`, `EffectSpec`, dB helpers    |
| `l3o-dsp`               | `Processor` trait and all effects + analysis (pure, offline-testable)                |
| `l3o-io`                | cpal playback, flexaudio capture, conversion/resampling, render graph                |
| `l3o-engine`            | RT mixer: buses → Monitor/Stream mixes, control queue, ramps                         |
| `l3o-platform`          | Backend detection (PipeWire presence)                                                |
| `l3o-pw`                | PipeWire virtual sinks, ownership + idempotent lifecycle                             |
| `l3o-daemon`            | `l3od`: engine process, IPC v2 server, config + presets                              |
| `l3o-cli`               | `l3o`: diagnostics + daemon control                                                  |
| `l3o-gui`               | iced client over the daemon socket                                                   |
| `xtask`                 | Workspace automation (`cargo xtask check`)                                           |
| `vendor/flexaudio-core` | Reviewed fork of flexaudio-core with ringbuf bumped to 0.6 (fixes RUSTSEC-2026-0293) |

Key invariants to respect when modifying the build:

- `cpal` is pinned to **0.16** to stay in sync with flexaudio; two cpal
  versions conflict on `links = "alsa"`. Verify with
  `cargo tree -i alsa-sys`.
- Drop the `vendor/flexaudio-core` patch once upstream publishes ringbuf ≥ 0.5.2.

---

## 4. Verifying the build (smoke tests)

All of these need a reachable audio server (run inside a graphical/desktop
session, not over plain SSH or in a headless container):

```sh
cargo run -p l3o-cli -- status                          # version + backend
cargo run -p l3o-cli -- devices                         # output + capture devices
cargo run -p l3o-cli -- processes                       # apps owning an audio session
cargo run -p l3o-cli -- caps                            # capture capability snapshot
cargo run -p l3o-cli -- tone --hz 440 --secs 1          # faded test tone
cargo run -p l3o-cli -- latency --device "pipewire"     # format + buffer/latency estimate
```

Every command exits non-zero on failure, so they are scriptable. `status`
should report `platform backend: pipewire` on a normal Linux desktop.

---

## 5. Using it

### 5.1 Start the daemon

```sh
cargo run -p l3o-daemon            # or ./target/debug/l3od
# optional: ./target/debug/l3od --block-frames 256   (default 128)
```

`l3od` is a long-lived headless process. It binds a user-session Unix socket
at `$XDG_RUNTIME_DIR/l3o/control.sock` (0600, same-user peers only), loads
its config/presets, and waits for clients. Leave it running.

If you only use the GUI you can skip this step: `l3o-gui` starts `l3od` by
itself when nothing answers on the socket (see §5.4). Start the daemon by hand
when you want to drive it from the CLI, keep it under your own supervision, or
pass `--block-frames`.

### 5.2 Control the engine from the CLI

```sh
l3o daemon status                  # engine state, per-bus peak/rms, callback stats
l3o daemon start                   # engine: running
l3o daemon stop                    # engine: stopped (daemon keeps answering)
l3o daemon shutdown                # engine stopped, `L3O …` sinks removed, daemon exits
l3o daemon set-bus 4 --gain-db -12 --mute      # bus gain/mute (10 ms ramp)
l3o daemon set-send 4 --mix stream --off       # per-bus send enable/gain
l3o daemon set-send 4 --mix monitor --gain-db -6
l3o daemon set-master --monitor-gain-db -3 --stream-mute
```

Default bus layout (stable IDs — do not reuse or reorder):

| ID  | Bus    | Default chain                               |
| --- | ------ | ------------------------------------------- |
| 0   | Game   | none                                        |
| 1   | Chat   | none                                        |
| 2   | Media  | none                                        |
| 3   | Aux    | none                                        |
| 4   | Mic    | gate → EQ → compressor → de-esser → limiter |
| 5   | System | none                                        |

`set-send` targets a mix: `monitor` (your headphones) or `stream` (audience).
This is the core of Streamer Mode — e.g. keep Chat in your ears but exclude
it from the stream, or send the mic to the audience only.

### 5.3 The full IPC surface

The CLI exposes only the engine-control subset. The daemon's versioned JSON
protocol (`l3o_daemon::ipc::Request`) additionally covers:

- **Effect chains**: `SetChainBypass`, `SetEffectBypass`, `ReorderChain`,
  `ResetChain` per bus.
- **Presets**: `LoadPreset`, `SavePreset`, `RemovePreset`, `ListPresets`
  (validated, atomic, symlink-safe, with last-known-good restore). Save and
  remove echo the resulting list, so clients never display a stale preset.
- **Config**: `GetConfig`, `SetConfig` patch (devices, block size, theme,
  language, hotkey bindings). `SetConfig` echoes the applied config, so a
  client can refresh its theme/language without a second round trip.
- **Devices**: `ListOutputDevices` enumerates the physical outputs visible to
  the daemon (the same cpal names the engine uses), so the settings menu can
  offer a list instead of a free-text field. The selected `output_device` is
  read when the engine starts, so a change applies on the next start.
- **Per-bus outputs**: `SetBusOutput { id, device }` routes one bus to its own
  physical device (`None` = the Monitor mix). Unlike `output_device` this is an
  engine-level routing change, so the daemon restarts a running engine to apply
  it immediately; devices are opened at engine start. The routing is stored on
  the bus, so it travels in presets and in every `StatusReport`.
- **Subscriptions**: `Subscribe` switches a connection to push mode for live
  meters/status (30–60 Hz).
- **Safety**: `Panic` (sticky global mute that rejects mutating requests
  until `PanicClear`) and the "hear the stream" engine tap.

Today these are driven by the GUI (and integration tests); scripting them
means speaking the socket protocol from `l3o_daemon::ipc` or adding a CLI
subcommand (see §7).

### 5.4 Use the GUI

```sh
cargo run -p l3o-gui
```

Opening the app is enough to have a working mixer: if no daemon answers, the
GUI launches `l3od` and, when it did, also starts the engine. If a daemon was
already running it is reused as-is (a deliberate engine stop stays stopped).
The daemon is detached, so closing the window never cuts audio.

Add `-v` (or `--verbose`) to see debug logs in that same terminal: the flag
switches this project's crates to `debug` (wgpu/winit stay at `warn`) and is
forwarded to a daemon the GUI starts. `RUST_LOG=l3o_gui=trace` wins when you
need more detail and no flag is given. Logs are written to stderr.

Four tabs, all thin views over daemon state:

- **Mixer** (`1`): per-bus strips with faders, meters, mute, Monitor/Stream
  send toggles, and the two master sections.
- **Rack** (`2`): per-bus effect chain with bypass/reorder/reset.
- **Presets** (`3`): load/save/remove/list.
- **Settings** (`4`): language (EN/ES), theme, block size, the system output
  device, **per-bus physical outputs** (each bus to its own device or to the
  Monitor mix), and hotkey bindings.

Shortcuts: `1`–`4` switch tabs, `Ctrl+H` toggles "hear the stream",
`Ctrl+P` toggles global panic. The daemon stays authoritative: rejected ops
keep prior state and surface a reconciliation banner.

`l3od` is a separate process: the GUI only talks to it over the socket. If the
automatic launch fails (binary missing, socket not bindable), the window says
so after a few failed attempts, shows the reason in the banner, tells you how
to start it, and disables the engine/panic/hear-stream controls — they would
have nowhere to go. The background worker keeps retrying, so starting `l3od`
later reconnects on its own without reopening the GUI.

### 5.5 What a real session looks like today

On Linux, `l3od` creates one virtual sink per bus at startup, so the sound
console lists `L3O Game`, `L3O Chat`, `L3O Media`, `L3O Aux`, `L3O Mic`,
`L3O System` and `L3O Stream`. Point an application at `L3O Game` and its
audio arrives on the Game bus. Check with `wpctl status`, `pw-cli ls Node |
 grep L3O` or `pactl list short sinks`; `l3od -v` logs `bus sinks ready`.
Stopping the daemon removes the sinks.

The sinks are `adapter` nodes over `support.null-audio-sink`, which is what
gives them monitor ports and a working volume/mute parameter. That matters:
a bare null-sink node has no monitor ports, so the per-bus capture has nothing
to read, and it reads as 0 % in the mixer. If the `adapter` factory is missing
(PipeWire started without `libpipewire-module-adapter`) the daemon logs a
debug line and falls back to a bare node — sinks appear but stay silent.

What a working session looks like:

1. Open the GUI; it starts `l3od` and the engine. (Or start `l3od`, then
   `l3o daemon start`.)
2. Point a player at `L3O Game` → `l3o daemon status` shows bus 0
   `peak`/`rms` moving, and you hear it on the monitor device.
3. Talk into the mic → bus 4 moves. Play anything to the default output →
   bus 5 (System) moves.
4. Shape the mic with its built-in chain; adjust gains/sends/masters live —
   every change ramps click-free.
5. Close the GUI whenever — audio keeps running.

Still pending: the `L3O Stream` playback leg (OBS captures silence) and
automatic per-app rules — today you pick the sink in each app's own UI. See
`docs/routing.md`.

The full hardware smoke/soak checklists (including failure injection and the
8-hour soak) are in `phase1-qa.md`.

---

## 6. Testing and quality gates

```sh
cargo xtask check          # fmt --check + clippy -D warnings + tests
cargo test --workspace     # 60+ tests, all offline/headless-safe
cargo bench -p l3o-dsp     # criterion effect benchmarks
cargo deny check licenses  # license audit (cargo-deny is in the dev shell)
```

CI runs the full suite on Linux plus `cargo check` on Windows/macOS. Rules
that keep the suite trustworthy:

- Audio tests are **offline**: buffers are fed through `Processor`/`Engine`
  directly; never require a sound card.
- The render path is allocation- and lock-free after `prepare` (enforced by a
  counting-allocator test), and every amplitude change ramps in 5–20 ms
  (click-free, proven in `crates/l3o-engine/tests/ramp.rs`).
- Keep `unsafe` out of the workspace unless unavoidable and documented.

---

## 7. Extending it (common tasks)

**New DSP effect** — implement `l3o_dsp::Processor` (`prepare` /
`process` / `reset` / `latency_frames`), keep `process` free of allocation,
locking, logging, and panics; add offline tests (impulse/sine/silence/null)
and a criterion benchmark if it is expensive. Describe it in
`l3o_core::EffectSpec` so presets can carry it.

**New bus** — add it in `Preset::default_layout` (`crates/l3o-core/src/lib.rs`)
with a fresh stable `BusId`; engine and persistence pick it up automatically.
Never reuse old IDs.

**New CLI command** — add a `Command` variant in
`crates/l3o-cli/src/main.rs` and handle it in `run`; keep it non-interactive
and non-zero-exiting on failure.

**New persisted setting** — add the field with `#[serde(default)]` in
`l3o-core`, give it a sensible `Default`, add a backwards-compatibility
deserialization test, and wire it through `Engine::apply_preset` with
smoothing.

Release checklist (from the README): bump `[workspace.package] version`,
update README/master status, run `cargo xtask check` and
`cargo deny check licenses`, tag `vX.Y.Z`.

---

## 8. Troubleshooting

| Symptom                                             | Cause / fix                                                                                                                                                                                                                  |
| --------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `No output device`, empty device list               | Outside a graphical session (SSH/CI/container). The CLI needs a reachable audio server.                                                                                                                                      |
| ALSA `Unknown PCM pulse/jack/oss`                   | Harmless enumeration noise; PipeWire devices are unaffected.                                                                                                                                                                 |
| `platform backend: unsupported`                     | No PipeWire socket at `$XDG_RUNTIME_DIR/pipewire-0`. Start PipeWire in the session.                                                                                                                                          |
| `--device` selection fails                          | Names must match `l3o devices` exactly; first match wins on duplicates.                                                                                                                                                      |
| `links = "alsa"` conflict                           | A second cpal version crept in. `cargo tree -i alsa-sys`; pin cpal back to 0.16.                                                                                                                                             |
| `nix develop`: flake.nix untracked                  | `git add flake.nix` (or `-N`); flakes only see Git-known files.                                                                                                                                                              |
| Tone plays but nothing is heard                     | Check default sink, volume, and whether the stream was routed to a null sink/inactive profile.                                                                                                                               |
| `L3O …` sinks missing from the mixer                | `l3od` is not running, or it fell back to bare nodes: check `l3od -v` for `no adapter factory` and start PipeWire with `libpipewire-module-adapter`.                                                                         |
| Sinks listed but every bus meter stays at 0         | The bus capture is not running. `cargo run -p l3o-io --example capture_probe -- "L3O Game" 3` must print `chunks>0`.                                                                                                         |
| GUI says the daemon is not running                  | Build it: `cargo build -p l3o-daemon --bins`; the GUI looks for `l3od` next to itself, in its parent directories or on `PATH` (override with `L3O_DAEMON`). A wedged own-daemon holding the socket is stopped automatically. |
| Linker `cannot find -lgcc_s` (bare shells on NixOS) | Build through `nix develop`; the bare shell lacks the linker environment.                                                                                                                                                    |

---

## 9. Current limitations

- The `L3O Stream` leg has a sink but no playback stream yet, so OBS
  captures silence; automatic per-app routing rules are designed but not
  wired (select the sink in each app instead).
- `L3O Mic` / `L3O System` sinks exist for parity but do not feed buses 4–5:
  those keep the physical microphone and the default output's loopback.
- Denoise reports a controlled `unavailable` fallback (RNNoise backend is
  offline-only); the mic chain runs without denoise.
- No tray icon or global hotkey registration; only in-app shortcuts work.
- No master-mix clip indicators; per-effect bypass state is not echoed in
  `StatusReport`.
- GUI is keyboard-operable but not screen-reader operable (iced platform
  limit).
- Packaging (NixOS module, AppImage/Flatpak, MSI, macOS bundle) is scheduled
  for M5–M7; only `cargo install`-style builds exist today.
