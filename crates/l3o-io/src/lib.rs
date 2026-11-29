//! Audio device I/O: playback through cpal, capture through flexaudio.
//!
//! Capture is delegated to `flexaudio` (mic, sink monitors and per-process);
//! playback uses cpal 0.16, the same version flexaudio depends on, so only one
//! copy of `alsa-sys` is linked.
//!
//! # How it is built
//!
//! - `run::start` opens the output device (the render clock), one capture
//!   stream per bus, and one extra cpal stream per per-bus output. It returns
//!   a `DeviceRun` that owns the poller threads and the streams.
//! - A capture stream is `flexaudio::open` followed by `start()`, then a
//!   thread pulls with `poll_chunk` and pushes fixed chunks into the graph
//!   queue. Opening without `start` yields silence forever.
//! - `graph::RenderGraph` assembles blocks, runs the engine and converts the
//!   Monitor mix to the device rate/layout. It also writes two optional
//!   allocation-free taps used by the daemon: the audience mix and the
//!   post-chain mic.
//! - `fanout` feeds per-bus physical devices from a ring; `convert` holds the
//!   resampler and channel adaptation; `output`/`capture` do enumeration and
//!   the test tone.
//!
//! Per-bus sink captures must use `exclude_self = false`: on Linux that flag
//! switches flexaudio to its fan-in path, which ignores the target sink. The
//! optional `System` bus is the exception: it captures the default output and
//! excludes our own playback to avoid a feedback loop.


pub mod capture;
pub mod convert;
pub mod fanout;
pub mod graph;
pub mod output;
pub mod run;

pub use capture::{
    CaptureDeviceInfo, ProcessEntry, capabilities_report, list_capture_devices, list_processes,
};
pub use convert::{ConvertError, LinearResampler, adapt_channels, to_device_samples};
pub use fanout::{BusOutput, DirectCounters, DirectOutputStats};
pub use graph::{
    CaptureChunk, RenderGraph, RenderStats, RenderStatsSnapshot, SourceSnapshot, SourceTelemetry,
    Taps, chunk_queue,
};
pub use l3o_dsp::denoise::{DenoiseStatus, Denoiser, NoopDenoiser};
pub use output::{
    OutputDeviceInfo, OutputSummary, describe_output, list_output_devices, play_tone,
};
pub use run::{DeviceRun, start as start_device_run};

/// Errors produced by the I/O layer.
#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("no output device is available")]
    NoOutputDevice,

    #[error("output device not found: {0}")]
    DeviceNotFound(String),

    #[error("invalid tone parameter: {0}")]
    InvalidTone(String),

    #[error("device enumeration failed: {0}")]
    Devices(#[from] cpal::DevicesError),

    #[error("could not read the device name: {0}")]
    DeviceName(#[from] cpal::DeviceNameError),

    #[error("could not read the default output configuration: {0}")]
    DefaultConfig(#[from] cpal::DefaultStreamConfigError),

    #[error("could not build the output stream: {0}")]
    BuildStream(#[from] cpal::BuildStreamError),

    #[error("could not start the output stream: {0}")]
    PlayStream(#[from] cpal::PlayStreamError),

    #[error("unsupported sample format: {0}")]
    UnsupportedFormat(String),

    #[error("capture backend error: {0}")]
    Flexaudio(#[from] flexaudio::Error),
}
