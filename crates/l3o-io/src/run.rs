//! Live device wiring: flexaudio capture streams feed the render graph and
//! cpal plays the monitor mix.
//!
//! This is the P1.3 "real Linux" path: it needs actual hardware and is
//! covered by the smoke-test checklist, not unit tests. Nothing here panics
//! on the audio path; failures return `Err` or move a counter.
//!
//! The caller takes the engine's [`l3o_engine::ControlSender`] before handing the engine
//! to [`start`]; this module owns no control surface.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use l3o_core::{BusId, CANONICAL_SAMPLE_RATE};
use l3o_engine::Engine;

use crate::graph::RenderStatsSnapshot;

use crate::IoError;
use crate::graph::{CaptureChunk, RenderGraph, RenderStats, SourceSnapshot, SourceTelemetry};

/// Keeps the capture pollers and the output stream alive.
///
/// Each capture stream is owned by its poller thread, so it stays open for
/// exactly as long as the poller runs; stopping joins the threads, which
/// drops the streams.
pub struct DeviceRun {
    _output: cpal::Stream,
    /// One extra cpal stream per bus assigned to its own device.
    _direct: Vec<cpal::Stream>,
    direct_counters: Vec<crate::fanout::DirectCounters>,
    pollers: Vec<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    stats: RenderStats,
    source_telemetry: Vec<(BusId, SourceTelemetry)>,
    engine_latency_ms: f32,
}

impl DeviceRun {
    /// Live render statistics (updated by the output callback).
    pub fn stats(&self) -> RenderStatsSnapshot {
        self.stats.snapshot()
    }

    /// Ring health of every per-bus direct output, for `Status`.
    pub fn direct_stats(&self) -> Vec<crate::fanout::DirectOutputStats> {
        self.direct_counters
            .iter()
            .map(|counters| counters.snapshot())
            .collect()
    }

    /// Per-source telemetry (peak/RMS/underflow/stall), callback-updated.
    pub fn source_snapshots(&self) -> Vec<SourceSnapshot> {
        RenderGraph::source_snapshots_from(&self.source_telemetry)
    }

    /// Engine-side latency for one block in milliseconds (device buffer
    /// excluded; add `describe_output`'s estimate for a round-trip figure).
    pub fn engine_latency_ms(&self) -> f32 {
        self.engine_latency_ms
    }
}

impl DeviceRun {
    /// Requests shutdown and waits for the capture pollers.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for poller in self.pollers.drain(..) {
            let _ = poller.join();
        }
    }
}

impl Drop for DeviceRun {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Opens the default (or selected) mic and system-loopback captures plus the
/// physical output, and starts rendering the mixer through it.
///
/// - `mic_device` / `system_device`: flexaudio device IDs (`None` = default).
/// - `output_device`: exact cpal device name (`None` = default output). This is
///   the Monitor device and the render clock.
/// - `bus_outputs`: buses routed to their own physical devices. Each distinct
///   device gets its own cpal stream, fed from the Monitor callback.
/// - `sink_captures`: buses fed from the monitor of an L3O PipeWire sink
///   (`L3O Game`, …). Empty when the daemon could not create the sinks.
/// - `system_capture`: opt-in catch-all loopback on bus 5. Off by default
///   because it re-captures apps that are already routed into an L3O sink.
/// - `taps`: ring ends for the audience mix and the processed mic; the
///   daemon feeds them to the `L3O Stream` / `L3O Microphone` devices.
#[allow(clippy::too_many_arguments)]
pub fn start(
    mic_device: Option<String>,
    system_device: Option<String>,
    output_device: Option<String>,
    bus_outputs: Vec<crate::fanout::BusOutput>,
    sink_captures: Vec<(BusId, String)>,
    engine: Engine,
    block_frames: usize,
    system_capture: bool,
    taps: crate::graph::Taps,
) -> Result<DeviceRun, IoError> {
    let host = cpal::default_host();
    let device = match &output_device {
        Some(name) => host
            .output_devices()?
            .find(|d| d.name().map(|n| n == *name).unwrap_or(false))
            .ok_or_else(|| IoError::DeviceNotFound(name.clone()))?,
        None => host
            .default_output_device()
            .ok_or(IoError::NoOutputDevice)?,
    };
    let monitor_name = device.name().ok();
    let config = device.default_output_config()?;
    let device_rate = config.sample_rate().0;
    let device_channels = config.channels() as usize;
    let sample_format = config.sample_format();
    let stream_config = config.config();

    let (direct_devices, direct_routing) =
        crate::fanout::plan(bus_outputs.iter(), monitor_name.as_deref());

    let mut direct_streams = Vec::new();
    let mut direct_feeds = Vec::new();
    let mut direct_counters = Vec::new();
    for (slot, name) in direct_devices.iter().enumerate() {
        let direct_device = host
            .output_devices()?
            .find(|d| d.name().map(|n| n == *name).unwrap_or(false))
            .ok_or_else(|| IoError::DeviceNotFound(name.clone()))?;
        let direct_config = direct_device.default_output_config()?;
        let direct_format = direct_config.sample_format();
        let (feed, sink, counters) = crate::fanout::direct_output(
            slot,
            name,
            direct_config.sample_rate().0,
            direct_config.channels() as usize,
            block_frames,
        )
        .map_err(|err| IoError::UnsupportedFormat(err.to_string()))?;
        direct_streams.push(build_direct_stream(
            &direct_device,
            &direct_config.config(),
            direct_format,
            sink,
        )?);
        direct_feeds.push(feed);
        direct_counters.push(counters);
    }

    let mut graph = RenderGraph::new(engine, block_frames, device_rate, device_channels, 8192)
        .map_err(|err| IoError::UnsupportedFormat(err.to_string()))?;
    graph.set_direct_outputs(direct_routing, direct_feeds);
    graph.set_taps(taps);
    let engine_latency_ms = graph.engine_latency_ms();

    let stop = Arc::new(AtomicBool::new(false));
    let mut pollers = Vec::new();

    let open = |device_id: Option<String>, kind: flexaudio::SourceKind, exclude_self: bool| {
        flexaudio::open(flexaudio::StreamConfig {
            device_id,
            kind,
            exclude_self,
            ..Default::default()
        })
    };

    // Default layout: bus 4 "Mic", bus 5 "System".
    //
    // `exclude_self` must stay on for these two: the system loopback captures
    // the default sink monitor, which carries our own output. On Linux it also
    // switches flexaudio to its fan-in path, which deliberately ignores
    // `device_id`.
    if let Ok(stream) = open(mic_device, flexaudio::SourceKind::Mic, true) {
        match attach_polled_source(stream, &mut graph, BusId(4), &stop) {
            Ok(handle) => pollers.push(handle),
            Err(err) => tracing::warn!(%err, bus = 4, "cannot capture the microphone"),
        }
    }
    if system_capture
        && let Ok(stream) = open(system_device, flexaudio::SourceKind::SystemLoopback, true)
    {
        match attach_polled_source(stream, &mut graph, BusId(5), &stop) {
            Ok(handle) => pollers.push(handle),
            Err(err) => tracing::warn!(%err, bus = 5, "cannot capture the system output"),
        }
    }
    // Buses whose audio arrives through an L3O sink: capture that sink's
    // monitor. One source per bus, so the daemon only lists buses that have
    // no other capture (Game/Chat/Media/Aux).
    //
    // `exclude_self` must be *off* here: with an exclusion set flexaudio takes
    // the fan-in path and ignores `device_id`, so every bus would receive the
    // same "all apps except us" mix instead of its own sink monitor.
    for (bus, sink) in sink_captures {
        match open(
            Some(sink.clone()),
            flexaudio::SourceKind::SystemLoopback,
            false,
        ) {
            Ok(stream) => match attach_polled_source(stream, &mut graph, bus, &stop) {
                Ok(handle) => pollers.push(handle),
                Err(err) => {
                    tracing::warn!(%err, bus = bus.0, sink = %sink, "cannot start the bus sink capture");
                }
            },
            Err(err) => {
                tracing::warn!(%err, bus = bus.0, sink = %sink, "cannot capture the bus sink");
            }
        }
    }

    // Only now are all sources attached: the telemetry handles must include
    // them, or the daemon reports no per-bus meters at all.
    let (stats, source_telemetry) = graph.telemetry_handles();

    let output = build_output_stream(&device, &stream_config, sample_format, graph)?;
    output.play()?;
    for stream in &direct_streams {
        stream.play()?;
    }

    Ok(DeviceRun {
        _output: output,
        _direct: direct_streams,
        direct_counters,
        pollers,
        stop,
        stats,
        source_telemetry,
        engine_latency_ms,
    })
}

fn attach_polled_source(
    mut stream: flexaudio::Stream,
    graph: &mut RenderGraph,
    bus: BusId,
    stop: &Arc<AtomicBool>,
) -> Result<JoinHandle<()>, IoError> {
    // `flexaudio::open` only negotiates the source; capture starts with
    // `start()`. Without this call `poll_capture` stays empty forever and
    // every bus reads as stalled.
    stream
        .start()
        .map_err(|err| IoError::UnsupportedFormat(format!("cannot start the capture: {err}")))?;
    // Denoise is a source-level stage; the Noop fallback reports
    // "unavailable" until a realtime denoiser lands (see
    // l3o_dsp::denoise).
    let mut producer = graph
        .attach_source_plain(bus, 2, CANONICAL_SAMPLE_RATE, 32, 8192)
        .map_err(|err| IoError::UnsupportedFormat(err.to_string()))?;
    let stop = Arc::clone(stop);
    Ok(std::thread::spawn(move || {
        let mut stream = stream;
        while !stop.load(Ordering::Relaxed) {
            match stream.poll_chunk() {
                Some(chunk) if chunk.frames > 0 => {
                    let channels = (chunk.data.len() / chunk.frames).max(1);
                    if producer
                        .push(CaptureChunk {
                            samples: chunk.data,
                            channels,
                            // flexaudio's tap output is canonical 48 kHz.
                            rate: CANONICAL_SAMPLE_RATE,
                        })
                        .is_err()
                    {
                        tracing::warn!(bus = bus.0, "capture queue full; dropping chunk");
                    }
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }))
}

fn build_output_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    graph: RenderGraph,
) -> Result<cpal::Stream, IoError> {
    let err_fn = |err| tracing::error!(%err, "output stream error");
    macro_rules! build {
        ($t:ty) => {{
            let mut graph = graph;
            device.build_output_stream(
                config,
                move |data: &mut [$t], _: &cpal::OutputCallbackInfo| graph.render(data),
                err_fn,
                None,
            )
        }};
    }
    match format {
        cpal::SampleFormat::I8 => build!(i8),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::I24 => build!(cpal::I24),
        cpal::SampleFormat::I32 => build!(i32),
        cpal::SampleFormat::I64 => build!(i64),
        cpal::SampleFormat::U8 => build!(u8),
        cpal::SampleFormat::U16 => build!(u16),
        cpal::SampleFormat::U32 => build!(u32),
        cpal::SampleFormat::U64 => build!(u64),
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::F64 => build!(f64),
        other => return Err(IoError::UnsupportedFormat(format!("{other:?}"))),
    }
    .map_err(IoError::from)
}

/// One extra device stream: drains its direct-output ring into the callback.
fn build_direct_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    sink: crate::fanout::DirectSink,
) -> Result<cpal::Stream, IoError> {
    let err_fn = |err| tracing::error!(%err, "direct output stream error");
    macro_rules! build {
        ($t:ty) => {{
            let mut sink = sink;
            device.build_output_stream(
                config,
                move |data: &mut [$t], _: &cpal::OutputCallbackInfo| sink.fill(data),
                err_fn,
                None,
            )
        }};
    }
    match format {
        cpal::SampleFormat::I8 => build!(i8),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::I24 => build!(cpal::I24),
        cpal::SampleFormat::I32 => build!(i32),
        cpal::SampleFormat::I64 => build!(i64),
        cpal::SampleFormat::U8 => build!(u8),
        cpal::SampleFormat::U16 => build!(u16),
        cpal::SampleFormat::U32 => build!(u32),
        cpal::SampleFormat::U64 => build!(u64),
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::F64 => build!(f64),
        other => return Err(IoError::UnsupportedFormat(format!("{other:?}"))),
    }
    .map_err(IoError::from)
}
