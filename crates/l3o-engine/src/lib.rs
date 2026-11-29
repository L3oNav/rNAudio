//! The mixer graph: buses feed two independent mixes (Monitor and Stream).
//!
//! The engine is owned by the render thread; controls arrive over a bounded
//! queue and every amplitude change is click-free (see `docs/rt-design.md`).
//!
//! # How it is built
//!
//! - `Engine::new` resolves a `l3o_core::Preset` into per-bus runtime state
//!   (gain ramp, effect `Chain`, send ramps) and allocates its scratch buffer
//!   once. Nothing allocates afterwards.
//! - `Control` values are drained at block start; the queue is bounded and a
//!   full queue drops the control instead of blocking the audio thread.
//! - `process` / `process_routed` apply bus gain, the effect chain and both
//!   sends into a `MixAccumulator`. A bus with a direct-output slot leaves the
//!   Monitor mix but keeps its Stream send.
//! - `finish` applies the two master gains, implements "hear the stream"
//!   (monitor carries the post-master Stream mix) and scales direct slots by
//!   the Monitor master, so panic silences them too.
//!
//! Invariants: no allocation, no locks, no panics; every gain is a smoothed
//! ramp, so mute and panic never click.


mod control;
mod engine;

pub use control::{CONTROL_QUEUE_CAPACITY, Control, ControlError, ControlSender};
pub use engine::{Engine, EngineError, MixAccumulator};
