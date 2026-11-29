# Sonar-parity routing plan

Target: the SteelSeries Sonar topology in the diagram below. This document is
the implementation plan, not the policy: it maps every box/arrow to code that
exists, code that is dormant, or code that has to be written, and orders the
work so each phase is independently shippable.

```mermaid
flowchart LR
    subgraph PLAYBACK["Playback"]
        G0[Game] --> VG[("L3O Game")]
        C0[Chat] --> VC[("L3O Chat")]
        M0[Media] --> VM[("L3O Media")]
        A0[Aux] --> VA[("L3O Aux")]
        VG & VC & VM & VA --> ENG{{Mixer: gain + EQ per bus}}
        ENG --> MST[[Master mix]] --> OUT[Physical device]
        ENG -.-> ALT[Per-bus device]
    end
    MICIN[Mic] --> MPROC[Gate/EQ/Comp] --> VMI[("L3O Microphone")]
    ENG --> AUD[Audience mix] --> SDEV[("L3O Stream")] --> OBS[OBS]
```

## Current state (verified in code)

| Diagram element                                                     | Status                                                              | Where                                                               |
| ------------------------------------------------------------------- | ------------------------------------------------------------------- | ------------------------------------------------------------------- |
| `L3O Game/Chat/Media/Aux` sinks as adapter nodes with monitor ports | **Done**                                                            | `crates/l3o-pw/src/session.rs::create_sink`                         |
| App audio enters the matching bus                                   | **Done** (flexaudio monitor capture)                                | `crates/l3o-io/src/run.rs`                                          |
| Per-bus gain + EQ + effects                                         | **Done**                                                            | `crates/l3o-engine/src/engine.rs`, `crates/l3o-core/src/effects.rs` |
| Monitor mix → physical device                                       | **Done**                                                            | `l3o-io/src/graph.rs::produce_device_block`                         |
| Per-bus alternative physical device                                 | **Done**                                                            | `Bus.output`, `l3o-io/src/fanout.rs`                                |
| Independent Stream (audience) faders                                | **Done in the engine**                                              | `Bus.sends.stream`, `Request::SetBusSend`                           |
| Master Stream mix reaches listeners                                 | **Missing**: `accum.stream` is computed and discarded               | `l3o-io/src/graph.rs`                                               |
| `L3O Stream` playback stream                                        | **Dormant**: implemented, never called                              | `crates/l3o-pw/src/streams.rs::create_stream_out`                   |
| `L3O Microphone` virtual **input**                                  | **Missing**: we only expose sinks, no source                        | —                                                                   |
| Mic chain (gate, EQ, compressor, limiter)                           | **Done**                                                            | `l3o-core/src/effects.rs::mic_chain`                                |
| AI noise suppression ("ClearCast-like")                             | **Missing**: `NoopDenoiser`                                         | `crates/l3o-dsp/src/denoise.rs`                                     |
| `System` bus duplicate audio                                        | **Design smell**: catches every app, so routed apps are heard twice | `run.rs` bus 5 loopback                                             |
| Automatic app→bus rules                                             | **Missing**: user picks the sink per app                            | —                                                                   |
| 360° spatial audio                                                  | **Missing** (new DSP domain)                                        | —                                                                   |

Two facts drive the sequencing:

1. The engine already produces **two full mixes per block**
   (`MixAccumulator { monitor, stream, direct }`), and the Stream mix has
   per-bus faders. Only delivery is missing.
2. `l3o-pw` already contains the playback/monitor stream machinery
   (`streams.rs`, `MediaRegistry`), but nothing wires it up. It was superseded
   for capture by flexaudio and never used for playback.

## Cross-cutting rule: the render callback must stay RT-safe

Any tap that leaves the audio callback has to be a lock-free, allocation-free
`rtrb` push of **fixed-size `f32` slices**, never a `Vec`. The existing
`CaptureChunk { samples: Vec<f32> }` is fine on the PipeWire thread but cannot
be produced from `RenderGraph::render`. There is a counting-allocator test that
enforces this.

So each new tap is:

- `rtrb::Producer<f32>` owned by the graph, capacity = 4 × block × channels;
- consumer drained by the PipeWire session thread into its own staging buffer;
- an `overflow` counter surfaced in `RenderStats` (never a block or panic).

## Phase 0 — Mixer body: six channel strips (GUI)

This phase is orthogonal to P1/P2 (only `l3o-gui` changes) and can run in
parallel. It replaces the current strip row plus the separate master section
with a full-height mixer.

### Requested layout

```
┌─────────────────────────────────────────────────────────────────────────┐
│ top bar: connection · engine · hear stream · panic · tabs                │
├──────────┬──────────┬──────────┬──────────┬──────────┬──────────────────┤
│ MASTER ⚙ │ GAME   ⚙ │ CHAT   ⚙ │ MEDIA  ⚙ │ AUX    ⚙ │ MIC            ⚙ │
│ Headph…  │ L3O Game │ L3O Chat │ L3O Med… │ L3O Aux  │ fifine Microph…  │
│          │          │          │          │          │                  │
│    │     │    │     │    │     │    │     │    │     │    │             │
│   ▮      │   ▮      │   ▮      │   ▮      │   ▮      │   ▮              │
│          │          │          │          │          │                  │
│          │          │          │          │          │                  │
│   🔈     │   🔈     │   🔈     │   🔈     │   🔈     │   🔈             │
└──────────┴──────────┴──────────┴──────────┴──────────┴──────────────────┘
```

Six equal-width columns fill the height left below the nav:
`MASTER | GAME | CHAT | MEDIA | AUX | MIC`.

**Header (~64 px).** Small channel glyph on the left, channel name in its
accent color (uppercase, 14 px, semibold, letter-spaced), gear on the far right
(gray, lightens on hover). Glyphs are simple line-style SVGs: sliders
(Master), gamepad (Game), speech bubble (Chat), monitor with play badge
(Media), pen tool (Aux), microphone (Mic).

**Device label row.** One truncated line directly under the header, 13 px,
gray, ellipsis-clipped: the physical device the channel ends up on
("Headphones (Arctis … 10…"), the Mic's capture device.

**Fader area.** The body is empty dark space with a centered vertical track
from ~15 % to ~92 % of the column height. The white handle starts near the top
(~10–15 % down) at the default high level. The track is a 4 px rounded line;
below the handle it reads slightly brighter (filled level).

**Footer (~56 px).** A centered 40×40 square icon button (transparent
background, 1 px rounded border, gray speaker); it toggles that channel's
mute. Muted swaps the glyph to a muted speaker and tints it.

### Data mapping (what feeds each element)

| Element      | Source                                                                                                                                                |
| ------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| Column set   | Master + buses `0..=4`; bus 5 `System` only when `system_capture` is on (Phase 3)                                                                     |
| Name         | `Bus.name` uppercased; Master is a fixed label                                                                                                        |
| Accent       | GUI palette keyed by bus id (see _Theme tokens_)                                                                                                      |
| Device label | playback: `Bus.output`, else `Config.output_device`, else "System default"; Master: monitor output; Mic: `Config.input_device`, else "System default" |
| Fader value  | `Bus.gain_db` with the live-drag override already held in `App::drag`; Master = `Master.monitor_gain_db`                                              |
| Footer mute  | `Bus.muted`; Master = `Master.monitor_muted`                                                                                                          |
| Gear         | opens the channel panel (below)                                                                                                                       |
| Peak meter   | `StatusReport.sources[bus].peak` (see _Decision 1_)                                                                                                   |

### Interactions

- **Fader drag** reuses `Message::{FaderStart, FaderDrag, FaderEnd}` and the
  40 ms `GAIN_THROTTLE`; the release always sends the final value.
- **Mute** reuses `BusMuteToggled` / `MasterMuteToggled`.
- **Controls are dead without a daemon**: no `on_press` when disconnected, as
  today (iced renders them disabled).
- **Channel panel (`Message::ChannelSettings(id)`)**: a right-side panel
  (replaces the old in-strip rows) containing: output-device picker
  (`Request::SetBusOutput`), Monitor/Stream send enable + gain
  (`SetBusSend`), "Effects" button (switch to the Rack tab with that bus
  selected), and, for Master, both masters plus the hear-stream toggle.
  Rationale: the strip spec has no room for the send rows that exist today,
  but dropping the feature would be a regression.

### Theme tokens

| Token                  | Value                                                                                           |
| ---------------------- | ----------------------------------------------------------------------------------------------- |
| Strip background       | theme surface, 1 px border, radius 6 px                                                         |
| Accents                | Master `#e6e6ea`, Game `#5b8def`, Chat `#9b6dff`, Media `#ff9d4d`, Aux `#3fd0c9`, Mic `#ff6b81` |
| Secondary text         | `#8a8a90`, 13 px                                                                                |
| Track idle / filled    | `#2c2c31` / `#4a4a52`                                                                           |
| Handle                 | `#f2f2f4`, 10 px tall, radius 2 px                                                              |
| Muted icon/button tint | `#ff6b81` at 80 %                                                                               |

Values are starting points; tune against the reference screenshot.

### iced 0.14 implementation notes (verified against the pinned versions)

1. **Layout.** `body()` currently wraps every tab in `scrollable`; the Mixer
   tab must instead fill the viewport: `row(strips).width(Fill)` with each strip
   `container(...).width(FillPortion(1)).height(Fill)`. The fader area is a
   `column` of `Space` with `FillPortion(15)`, the fader with `FillPortion(77)`,
   and `Space` with `FillPortion(8)` — that reproduces the 15 %→92 % track.
2. **Fader.** `iced_audio::VSlider` supports a custom style through
   `VSlider::style(impl Into<VSlider::Style>)`: implement
   `iced_audio::style::v_slider::StyleSheet<Style = iced::Theme>` on a local
   struct and return `Appearance::Rect(RectAppearance { .. })` (background,
   filled portion, handle color/height). Caveat: the `Rect` appearance paints
   the **whole widget width**, so a 4 px visual rail also means a 4 px hit area.
   Two options:
   - **A (fast):** `Rect` with a narrower widget and accept a smaller grab
     area; or `Appearance::Classic` with a wide widget and a narrow rail
     (`ClassicRail { rail_widths: (2.0, 2.0), .. }`), losing the
     filled-below-handle look.
   - **B (exact):** a small canvas-based `Fader` widget (enable iced's
     `canvas` feature) that draws a 4 px rounded track, the filled portion and
     the white handle inside a 24 px hit area, and handles drag gestures
     itself. ~200 lines, no engine changes, exact pixels.
     Recommendation: B for fidelity; keep A as the fallback if canvas drag
     interaction proves fiddly.
3. **Icons.** Enable iced's `svg` feature: `iced = { features =
["image-without-codecs", "svg"] }`, embed assets with
   `svg::Handle::from_memory(include_bytes!("../assets/icons/gamepad.svg"))`.
   The SVG widget renders the file as-is, **it cannot tint**; ship gray
   line icons and express the accent color in the name only, plus a separate
   pre-colored `speaker-muted.svg` (or a canvas path) for the muted state.
4. **Letter spacing.** iced 0.14 has no `letter_spacing` on `text` (checked in
   `iced_widget-0.14`/`iced_core-0.14`). Options: (a) ship without tracking —
   still uppercase/semibold; (b) draw the name per glyph in the same canvas
   that hosts the fader; (c) a tiny custom text widget. Default to (a) and
   treat tracking as polish.
5. **Ellipsis.** `text` has no `text_overflow`; truncation must be done in the
   view layer (measure is not available) — use `wrapping(Wrapping::None)` +
   `Length::Fill` inside a clipped `container`, or pre-truncate the string to
   the column width with a rough character budget and append "…".
6. **Icon buttons.** `button(svg(...)).width(40).height(40)` with a custom
   `button::Style` (transparent background, 1 px border, radius 6 px) and a
   `hovered` variant for the gear. `tooltip` is available in
   `iced_widget-0.14` for icon-only affordances.

### Files

- `crates/l3o-gui/src/app.rs`: `mixer_view`, `strip`, `send_row`,
  `master_section`, `master_column` are replaced by the new layout;
  `body()` stops wrapping the Mixer tab in `scrollable`.
- New `crates/l3o-gui/src/view/` (`mixer.rs`, `strip.rs`, `theme.rs`,
  `icons.rs`, `fader.rs` if option B) — `app.rs` is already 1300+ lines.
- `crates/l3o-gui/src/model.rs`: `channel_panel: Option<u32>` plus
  `ChannelSettings`; `mixer_buses()` hiding `System` unless enabled.
- `crates/l3o-gui/src/i18n.rs`: `MIXER_MASTER`, `MIXER_DEVICE_DEFAULT`,
  `MIXER_CHANNEL_SETTINGS`, `MIXER_MUTE`/`MIXER_UNMUTE` tooltips.
- `crates/l3o-gui/assets/icons/*.svg`, `crates/l3o-gui/Cargo.toml`
  (`svg`, and `canvas` if option B).
- No daemon/IPC change is needed for the strip itself.

### Decisions to confirm

1. **Peak meter.** The spec says the fader area is empty except for the track.
   Today each strip shows a peak bar, which is how routing is verified.
   Proposal: a 2 px meter drawn directly behind the track (idle = invisible),
   so the strip still looks empty at rest. Alternative: drop it and rely on the
   Rack/status page.
2. **Master column.** The engine has two masters (Monitor and Audience).
   The single Master fader/mute drives the **Monitor** master; the gear panel
   exposes the Audience master and hear-stream. Confirm this is the intended
   mapping.
3. **System channel.** Hidden by default; appears only with `system_capture`
   (Phase 3). Confirm.
4. **Sends.** Moved from the strip into the gear panel. Confirm this is
   acceptable (otherwise the strip needs a second footer row and no longer
   matches the reference).

### Acceptance checklist

- Window at the 780×480 minimum: six columns, equal width, no clipping of the
  mute button; at 960×600 the fader area grows with the window.
- Dragging a fader is smooth (throttled), the handle follows the pointer, and
  the dB value sent on release matches the handle position.
- Mute toggles update the icon and the daemon state, and the icon returns on
  unmute; the control is disabled when the daemon is unreachable.
- Gear opens the channel panel with the correct device/sends and closes on
  Escape; the Rack shortcut from the panel selects the same bus.
- Device label updates immediately after `SetBusOutput` or a config change and
  truncates without pushing the layout wider.
- No regressions in the existing model tests; new tests for
  `mixer_buses()` and `ChannelSettings` routing.

## Phase 1 — Deliver the audience mix (`L3O Stream`)

Goal: OBS selecting `L3O Stream` receives exactly the Stream mix.

1. `l3o-io/src/graph.rs`
   - Add `stream_tap: Option<rtrb::Producer<f32>>` and
     `set_stream_tap()`. After `engine.finish(&mut accum)` (which applies the
     Stream master), push `accum.stream` into the tap. Count overflows.
   - `run::start` gains a `stream_tap: Option<Producer<f32>>` parameter.
2. `l3o-pw/src/session.rs`
   - New command `Command::StreamOut { instance, sink_name, reply }` that
     resolves `L3O Stream`'s global id, calls `streams::create_stream_out`, and
     returns the consumer (or connects the media registry consumer).
   - Reuse `MediaRegistry`, but drain the new `f32` ring rather than
     `CaptureChunk` to avoid render-side allocation.
3. `l3o-daemon/src/daemon.rs`
   - `start_pipewire()` keeps the session plus a `MediaRegistry`.
   - `start_engine()` creates the stream-out stream once (idempotent) and hands
     its producer to `start_device_run`.
   - `shutdown()` / engine stop destroy it (links are dropped with the handle).
4. Tests
   - Offline: feed a fixed preset through `RenderGraph`, read the tap, assert
     the audience mix equals `bus × stream send × stream master` and that a
     muted bus is absent.
   - Headless PipeWire integration: `L3O Stream` node gets a linked stream and
     the first 200 ms are non-silent when the engine renders a tone.

Acceptance: playing a tone into `L3O Game` and recording `L3O Stream` with
`pw-cat` yields the tone at the configured Stream send; `underruns` stays 0.

## Phase 2 — Virtual microphone (`L3O Microphone`)

Goal: Discord/OBS/games select `L3O Microphone` as an input and hear the
processed mic.

1. `l3o-pw/src/streams.rs`
   - `create_source_out(core, …, instance)` — `pw_stream` direction
     **Output**, `media.class = Audio/Source`, `node.name =
"L3O Microphone"`, `node.description = "L3O Microphone"`,
     `tags::BUS = mic`. Explicit link is not needed (it is a source apps link
     to); it must publish through the normal stream/adapter path.
2. `l3o-io`
   - `RenderGraph`: tap the Mic bus **post-chain, pre-send**. `process_routed`
     already applies gain + chain in place, so `source.block` after the call is
     the processed signal; copy bus 4's block into a second fixed-size ring.
   - `run::start` takes `mic_tap: Option<Producer<f32>>`.
3. `l3o-daemon` + `Config`
   - `Config.mic_output: bool` (default true) and
     `ConfigPatch.mic_output`, plus `Request::SetConfig` support.
   - Start/stop the source stream with the engine, like Phase 1.
4. Safety
   - The Mic bus monitor/stream sends are independent of the tap: enabling the
     virtual mic never changes what the operator hears.
   - Watch for feedback: the virtual mic must not be captured by any L3O sink
     (apps select it as an _input_, never as an output).

Acceptance: `pw-cat --record --target "L3O Microphone"` records the mic with
gate/EQ/compressor applied; toggling the chain changes the recording; disabling
`mic_output` removes the device immediately.

## Phase 3 — Remove the duplicate-audio path

Today bus 5 (`System`) captures every application stream except ours, so an app
routed into `L3O Game` is heard on bus 0 _and_ bus 5.

Decision: `System` is **opt-in** (default off), matching Sonar, which has no
catch-all channel.

1. `Config.system_capture: bool` (default `false`) + patch + GUI toggle.
2. `run::start` only opens the bus 5 loopback when enabled; otherwise the bus
   is simply silent (channel strip still exists for preset compatibility).
3. Docs: explain that unrouted apps are still audible — they play straight to
   the physical device, outside the mixer, and are intentionally not streamed.

Acceptance: with the default config, a tone in `L3O Game` appears only on bus
0; enabling `system_capture` makes it appear on bus 5 too.

## Phase 4 — Per-channel device routing (polish)

`Bus.output` already sends a channel to its own device and keeps its Stream
send. Remaining work is UX and robustness:

- GUI: a "Device" picker per strip (Settings already has `SetBusOutput`), with
  a clear "Monitor mix" default and a warning when a bus leaves the monitor.
- Daemon: on engine start, if a configured device disappeared, fall back to
  the Monitor mix **and report it** instead of failing the whole engine.
- Tests: direct bus still appears in the audience mix; panic silences it.

Acceptance: `Chat → headset`, `Game → speakers` from the diagram works while
both still stream.

## Phase 5 — Automatic app→bus rules (optional, Linux reality)

The diagram's arrows start at applications, but Linux has no per-app route API
that apps honor; the mixer must move their streams.

- Watch `Stream/Output/Audio` nodes through `l3o-pw` (already has a persistent
  registry cache).
- Store rules in the preset: `{ match: app name / binary, bus }`.
- Apply by moving the stream's target sink (WirePlumber metadata or
  `link-factory`, whichever works on both targeted configurations) and keep a
  `rejected` state in the UI when the session manager refuses.
- Always keep manual selection as the fallback; document the difference from
  Windows.

Acceptance: with a rule `discord → Chat`, launching Discord routes its output
to `L3O Chat` within ~1 s and the Chat meter moves.

## Phase 6 — Realtime noise suppression

`l3o-dsp/src/denoise.rs` documents the gap: the bundled denoiser is a file
processor, not a frame processor. Plan:

- Integrate a frame-based RNNoise implementation behind the existing
  `Denoiser` trait (48 kHz, 10 ms frames, state carried across blocks).
- Keep `NoopDenoiser` and the `Unavailable` status for builds without the
  feature; never break the chain.
- Offline fixtures: speech + noise WAVs, assert noise floor reduction and that
  speech is not gated away.
- UI: a mic-chain toggle, labeled "Noise suppression" (not "ClearCast"; that
  name is SteelSeries' and the algorithm is different).

Acceptance: `DenoiseStatus::Active`, mic recording has a measurably lower
noise floor, CPU cost measured on the render thread and reported in status.

## Phase 7 — 360° spatial audio (separate milestone)

This is a new DSP domain, not routing:

- HRTF convolution (SOFA/HRIR dataset, e.g. MIT KEMAR) per source position;
- per-bus pan/azimuth in the preset; head tracking later, not now;
- cost: convolution reverb engine + dataset licensing + per-block CPU budget;
- must degrade to stereo pan when no HRIR is loaded.

Recommendation: ship Phases 1–4 first; they complete the routing diagram.
Spatial audio gets its own plan with a CPU budget and a dataset decision.

## Dependency order

```mermaid
flowchart TD
    P0[P0 Mixer strips GUI] --> DONE[Sonar routing parity]
    P1[P1 Stream playback] --> P4[P4 Device routing polish]
    P1 --> P5[P5 App rules]
    P2[P2 Virtual mic] --> P6[P6 Denoise]
    P3[P3 System opt-in] --> P0
    P3 --> P5
    P4 --> DONE
    P6 --> DONE
    P7[P7 Spatial] -.-> DONE
```

Phase 0 (GUI) touches only `l3o-gui`, so it parallelizes with P1/P2. Phases 1
and 2 are independent of each other (both add a tap to `graph.rs`, so land the
tap helper once). Phase 3 is a prerequisite only for showing the `System`
channel in the mixer.

## Risks

| Risk                                     | Mitigation                                                               |
| ---------------------------------------- | ------------------------------------------------------------------------ |
| Render-callback allocation / lock        | fixed `rtrb` taps + counting-allocator test                              |
| Underruns in the OBS stream              | 4-block ring, count and report; `L3O Stream` keeps the sink alive        |
| Feedback loop via virtual mic            | mic source is an input device only; never captured into a sink           |
| Engine restart drops the streams         | create/destroy streams with the engine, not the daemon; re-link on start |
| WirePlumber vs. bare-PipeWire divergence | explicit links through `link-factory` (already the `l3o-pw` rule)        |
| Device hotplug while a bus is direct     | fallback to Monitor + explicit status warning, never a failed engine     |
| Denoise CPU spikes                       | measure in `RenderStats`; keep Noop fallback                             |

## Validation per phase

- Unit/offline: mix math, taps, rule parser, fallbacks (`cargo test`).
- Headless PipeWire harness (`crates/l3o-pw/tests`) for stream creation,
  linking and cleanup — `module-adapter` is already loaded there.
- Manual matrix on real hardware: `pw-play --target "L3O Game"` + `pw-cat`
  recording `L3O Stream` / `L3O Microphone`, per-bus peaks in
  `l3o daemon status`, OBS scene switching, engine restart, daemon shutdown
  (sinks must disappear).
