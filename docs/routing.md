# PipeWire routing policy (Phase 3)

This document is the routing design source referenced by `l3o-pw`. It records
the decisions required before Phase 3 implementation (plan gate 3): rule
precedence, clean-shutdown/crash restoration, ownership, and session-manager
coexistence.

The step-by-step implementation plan that completes the Sonar topology
(virtual microphone, audience mix delivery, `System` opt-in, app rules) lives
in [`plan-sonar-routing.md`](plan-sonar-routing.md).

## Status

- **Done**: `l3od` creates the seven owned sinks at startup (`L3O Game`,
  `L3O Chat`, `L3O Media`, `L3O Aux`, `L3O Mic`, `L3O System`, `L3O Stream`),
  so applications can select them as their output device. Each sink is created
  through PipeWire's `adapter` factory wrapping `support.null-audio-sink`:
  that is what gives the node its monitor ports and a working volume/mute
  parameter, i.e. what makes it a real sink in desktop mixers (a bare
  `spa-node-factory` node has no monitor ports and reads as 0 %). Buses 0–3
  capture their sink's monitor through flexaudio (`stream.capture.sink`,
  `target.object=<sink node.name>`), so audio routed into `L3O Game`,
  `L3O Chat`, `L3O Media` or `L3O Aux` arrives on that engine bus. Sinks are
  not lingered: stopping `l3od` removes them.
- **Invariant**: the per-bus capture must not exclude this process from its
  source (`exclude_self = false`). On Linux that flag switches flexaudio to
  its fan-in path, which deliberately ignores `target.object`, so every bus
  would receive the same "all apps except us" mix instead of its own sink
  monitor. Only the microphone and the `System` bus (which captures the
  default output and would otherwise feed our own playback back) use it.
- **Pending**: the `L3O Stream` sink has no playback stream yet (OBS captures
  silence), application rules / manual moves (§ _Routing precedence_) are
  designed but not wired, and the `L3O Mic` / `L3O System` sinks are created
  for parity but do not feed buses 4–5 — those keep the physical microphone
  and the default output's loopback, which is what prevents `L3O System` from
  swallowing every unrouted app. Consequence worth knowing: because `System`
  captures every application stream that is not the daemon's own, an app that
  _is_ routed into `L3O Game` is heard on both bus 0 and bus 5. Excluding just
  the routed streams needs the app-rules work below; until then, Phase 3 of
  [`plan-sonar-routing.md`](plan-sonar-routing.md) makes `System` opt-in
  (default off), which removes the duplication for the normal layout.

## Topology

`l3od` owns seven PipeWire virtual sinks (adapter nodes over a null audio
sink): one per bus (`L3O Game`, `L3O Chat`, `L3O Media`, `L3O Aux`,
`L3O Mic`, `L3O System`) plus the separate `L3O Stream` sink that OBS
captures. Application playback streams are routed **into** the bus sinks; the
daemon captures each sink's monitor feed into the engine bus of the same id.
The engine's master Stream mix is played back into the `L3O Stream` sink.

```
app ─► L3O Game sink ─► monitor ─► engine bus "Game" ─┬─► Monitor ─► headphones
                                                      └─► Stream  ─► L3O Stream sink ─► OBS
```

## Ownership and cleanup

- Every sink the daemon creates carries `l3o.instance=<id>` and `l3o.bus=<tag>`.
- The daemon destroys **only** nodes whose `l3o.instance` equals its own
  current instance id. Foreign nodes, user routes, and other clients' state
  are never touched.
- Sink monitor captures and the Stream playback are client streams owned by
  the daemon's PipeWire connection: the server removes them automatically when
  the daemon exits or crashes. They therefore need no stale-state cleanup.
- Sinks persist after a daemon crash (factory-created objects). The next
  daemon instance detects owned nodes from a _different_ instance id and
  replaces them (P3.1 behavior).

## Routing precedence

When the daemon decides where an application stream belongs:

1. **Manual move** (`l3o route move`): sticky for the lifetime of that stream
   node (a stream restart or device renegotiation re-evaluates rules).
2. **Rules** (persisted, validated data — see `l3o_core::routing`):
   a process-binary exact match beats an application-name exact match;
   within the same specificity the earliest rule in the file wins.
3. **Default**: unknown applications are routed to the `System` bus.

Rules never execute anything and never contain paths or shell fragments; they
are match data only. A rejected rule never changes active routing.

## Session-manager coexistence

Moving a stream means setting its `target.object` node property (via a
`SPA_PARAM_Props` param). WirePlumber and other session managers consume that
property and re-link the stream. On systems **without** a session manager the
property has no consumer, so after setting it the daemon waits a bounded
grace period, checks the graph, and creates the links itself with the core
`link-factory` if (and only if) nobody else did. On session-managed systems
WirePlumber links within milliseconds and the daemon leaves the graph alone.
This keeps behavior identical on bare PipeWire (including the headless CI
daemon) and full desktops, without ever linking a stream twice.

L3O's own streams (bus monitor captures, the `L3O Stream` playback) never
rely on a session manager: their links are always created explicitly by the
daemon.

## Restoration on shutdown and failure

- **Clean daemon shutdown**: owned sinks are destroyed; streams that were
  routed into them revert to the session manager's default routing when the
  target disappears. No other state is touched.
- **Engine stop** (daemon keeps running): sinks stay alive and routing
  persists; capture streams are disconnected and reconnected on the next
  engine start.
- **PipeWire restart**: the daemon's supervisor detects the dead connection,
  marks PipeWire state unavailable (bus sources stall silently), and
  reconnects with backoff. Reconnection re-ensures the sinks and re-attaches
  monitors and the Stream playback to the _same_ engine queues, so the engine
  keeps running throughout.
- **Crash**: no attempt is made to reconstruct arbitrary routing changes made
  outside L3O after a crash; stale owned sinks are replaced by the next
  instance.

## Clock and drift

Bus sinks, their monitor captures, and the `L3O Stream` playback live in the
PipeWire graph clock; the physical Monitor output is rendered on the cpal
(physical device) clock. These are treated as **independent clocks**: monitor
feeds pass through the same bounded resampler staging as every other capture
source, so queue fill stays bounded under drift (covered by the graph drift
test with a +0.1 % skewed source). Headless measurement of this pipeline is
recorded in the Phase 3 QA notes; a same-clock ALSA/PipeWire deployment only
reduces the drift the pipeline already absorbs.

## Latency budget

Contributors to the OBS path: engine block (2.67 ms at 128 frames) +
PipeWire capture/playback buffers (quantum-sized) + the `L3O Stream` sink
monitor that OBS taps. Measured end-to-end figures for the headless reference
pipeline are recorded in the Phase 3 QA checklist; per-hardware numbers go
into the release matrix.

## Limitations

- Process-tree clients (Chrome, Teams) share one binary name; a binary rule
  routes the whole tree. Per-PID rules are deliberately not supported (PIDs
  are recycled); rules match names, not processes.
- Protected or otherwise special audio stacks that a session manager cannot
  move are out of scope; they keep whatever routing the session manager
  gives them.
- Routing that users change _outside_ L3O while the daemon runs is respected
  until the stream restarts or a rule/manual move re-evaluates it.
- **Per-bus physical outputs** are implemented in `l3o-io::fanout`, below the
  PipeWire layer: a bus assigned to its own device (Settings, per bus) leaves
  the Monitor mix and is played by a dedicated cpal stream. There is still one
  render clock — the Monitor device callback runs the engine and pushes each
  direct stem into that device's bounded ring, and the device drains it in its
  own callback. On PipeWire every stream hangs off the same graph clock, so the
  rings only absorb scheduling jitter; on bare `hw:` devices the clocks really
  are independent and the rings absorb drift up to their capacity, with
  underruns/overruns counted instead of blocking. Direct buses still feed the
  Stream send and are silenced by panic through the monitor master.
- **A bus output is still not a device apps can target.** The `L3O Game` sink
  — the thing a game selects as its output — is created by `l3od` (see the
  status section above) but `L3O Stream` playback and the routing rules that
  move applications into those sinks are still pending.
