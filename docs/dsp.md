# DSP reference (Phase 2)

Built-in effects live in `l3o-dsp`, are described to the engine by
serializable specs in `l3o-core` (`EffectSpec`), and run inside per-bus
chains. Everything here applies after `prepare`; the render path performs no
allocation, no locking, and no logging.

## Chain

- Ordered effects, max [`MAX_CHAIN_EFFECTS`] (8) per bus. Buses without
  effects have an empty chain (bit-exact pass-through).
- **Control ops** (bypass, per-effect bypass, reorder, reset) permute or
  toggle existing slots — allocation-free, proven by
  `tests/chain_control_no_alloc.rs`.
- **Latency**: the approved simple sum of member latencies; only the limiter
  has latency today. Query per bus via `Engine::chain_latency_frames()`.
- `apply_preset` that changes effect *structure* rebuilds the chain and
  allocates (documented shortcut); gain/send/master updates never allocate.

## Gain

- Parameter: `gain_db` (−60..=+24). Ramps linearly over exactly 10 ms from
  the moment the target changes; terminal move lands exactly (click-free,
  proven in `crates/l3o-engine/tests/ramp.rs`).
- Reset: jumps to target. Latency: 0.

## Pan / Balance / Width

- `pan` −1..=1 (constant-power), `balance` −1..=1 (plain gains),
  `width` 0..=2 (mid/side multiplier; 0 = mono, 1 = unchanged).
- All ramp at 10 ms like gain. Reset: snap to target. Latency: 0.

## Parametric EQ

- Peaking-band cascade (spec allows 10–31; the node accepts any count within
  the chain limit) + optional HP/LP ends (RBJ biquads, normalized).
- Band gains ramp at 10 ms; coefficients recompute at block rate (pure math).
  Frequency/Q changes are immediate and may zipper — accepted for MVP.
- Silence in → silence out; extreme parameters (Q 0.1–20, ±24 dB, 10 Hz–22
  kHz) stay finite (tested).
- Reset: states cleared, gains snapped — bit-identical to a fresh node
  (tested). Latency: 0.

## Compressor

- Feed-forward, peak detector (per-channel peak, linked gain computer),
  soft knee (`knee_db`), attack/release/hold on the GR signal, makeup gain.
- Parameters: threshold −80..=+24 dB, ratio 1..=20:1, knee 0–24 dB,
  attack 0.05–500 ms, release 1–5000 ms, hold 0–1000 ms, makeup −12..=+24 dB.
- GR attack/release timing tested against envelope references (±1.5 dB and
  timing assertions in `dynamics.rs` tests), both block sizes.
- Reset: envelope and GR cleared. Latency: 0.

## Gate

- Hysteresis: opens at `open_db`, closes at `close_db` (must be ≤ open);
  attack/release/hold on the envelope; closed state ramps to silence.
- Reset: closes the gate and clears state. Latency: 0.

## Limiter

- Fixed lookahead delay + instantaneous GR attack + hold of exactly the
  lookahead + exponential release back toward unity (never past it).
- Parameters: ceiling −24..=0 dB, lookahead 0.1–20 ms, release 1–5000 ms.
- Post-lookahead signals cannot exceed the ceiling (tested); lookahead
  latency reported exactly and included in chain latency sums.
- Reset: delay line zeroed, GR released. Latency: exactly the lookahead.

## De-esser

- Linkwitz–Riley 4th-order crossover (two cascaded Butterworths each way, so
  low+high reconstruct the input exactly); the high band gets a fast-attack,
  ratio-limited downward compressor and is re-mixed at GR.
- Parameters: frequency 1–16 kHz, threshold −80..=+24 dB, ratio 1..=20,
  release 1–1000 ms.
- Reset: filters and envelope cleared. Latency: 0.

## Denoise (source level, outside chains)

- `Denoiser` trait wraps suppression; `NoopDenoiser` is the controlled
  fallback and reports `unavailable` in source telemetry. The planned
  RNNoise backend (flexaudio-denoise) is offline-only today, so the mic
  chain runs with the fallback and the status is visible via
  `l3o daemon status`.

## Analysis (`l3o_dsp::analysis`)

- Peak, RMS, BS.1770 integrated loudness (400 ms blocks, 75% overlap,
  absolute −70 LUFS gate + relative −10 LU gate), Goertzel spectrum bins.
- Documented tolerances (see `analysis.rs` tests): ±0.15 LU on the
  calibration relationships; EBU reference-vector validation is a Phase 2
  gate item. Not a certified loudness meter.

## Benchmarks (this machine, reference for the gate record)

`cargo bench -p l3o-dsp` — 128-frame stereo blocks at 48 kHz, deadline
2.667 ms, engine target p99.9 < 1.33 ms for the whole mixer:

| Effect | Time/block |
|---|---|
| EQ 10-band | ~10 µs |
| Compressor | ~5.6 µs |
| Limiter | ~4 µs |
| Gate | ~3.8 µs |
| De-esser | ~9 µs |
| Full mic chain | ~15 µs |
| EQ+compressor bus chain | ~6 µs |

The complete mic chain uses ~0.6% of the block budget on this machine.
Reference-hardware numbers become the regression baseline at the gate.
