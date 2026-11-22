//! Audio streams that live on the PipeWire session thread: per-bus monitor
//! captures and the `L3O Stream` playback.
//!
//! Links are created explicitly through the core `link-factory` and never
//! through a session manager, so the topology is identical with and without
//! WirePlumber (see `docs/routing.md`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pipewire as pw;
use pw::proxy::ProxyT;
use pw::spa::pod::Pod;

use crate::nodes::BusTarget;
use crate::registry::{CaptureChunk, MediaRegistry};
use crate::tags;
use crate::PwError;

/// Canonical media the streams negotiate. Everything internal runs at 48 kHz
/// stereo f32 (the engine's canonical format).
pub const STREAM_RATE: u32 = 48_000;
pub const STREAM_CHANNELS: u32 = 2;

/// How long to wait for a fresh stream's ports to appear before giving up.
const PORT_WAIT_ROUNDS: usize = 40;

/// One monitor capture: a client stream that taps a bus sink's monitor feed
/// and pushes blocks into the media registry. Dropping it removes links and
/// disconnects the stream.
pub(crate) struct MonitorHandle {
    pub target: BusTarget,
    stream: pw::stream::StreamBox<'static>,
    _listener: pw::stream::StreamListener,
    links: Vec<pw::link::Link>,
}

/// The `L3O Stream` playback: pops engine-rendered Stream blocks from the
/// registry and feeds the sink OBS captures. `underruns` counts blocks the
/// engine failed to deliver in time (playback emitted silence).
pub(crate) struct StreamOutHandle {
    pub stream: pw::stream::StreamBox<'static>,
    _listener: pw::stream::StreamListener,
    links: Vec<pw::link::Link>,
    pub underruns: Arc<AtomicU64>,
}

/// Links a stream node's ports to a peer's ports (direction decides who is
/// output and who is input) through the core link-factory. Returns kept-alive
/// link proxies: dropping a proxy destroys the link again.
fn link_nodes(
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    mainloop: &pw::main_loop::MainLoopRc,
    stream_node: u32,
    stream_dir: PortSide,
    peer_node: u32,
    peer_monitor: bool,
) -> Result<Vec<pw::link::Link>, PwError> {
    let stream_ports = wait_ports(mainloop, core, registry, stream_node, PORT_WAIT_ROUNDS)?;
    let mut peer_ports = wait_ports(mainloop, core, registry, peer_node, PORT_WAIT_ROUNDS)?
        .into_iter()
        .filter(|p| p.monitor == peer_monitor)
        .collect::<Vec<_>>();
    if stream_ports.is_empty() || peer_ports.is_empty() {
        return Err(PwError::Operation(format!(
            "no linkable ports: stream {stream_node} has {}, peer {peer_node} has {} ({peer_monitor})",
            stream_ports.len(),
            peer_ports.len()
        )));
    }

    // Both sides are stereo FL/FR; pair by sorted port id, which matches the
    // channel order for the two-channel nodes we create.
    peer_ports.sort_by_key(|p| p.id);
    let (outputs, inputs): (Vec<u32>, Vec<u32>) = match stream_dir {
        PortSide::Input => (
            peer_ports.iter().map(|p| p.id).collect(),
            stream_ports.iter().map(|p| p.id).collect(),
        ),
        PortSide::Output => (
            stream_ports.iter().map(|p| p.id).collect(),
            peer_ports.iter().map(|p| p.id).collect(),
        ),
    };

    let mut links = Vec::new();
    for (out_port, in_port) in outputs.into_iter().zip(inputs) {
        let props = pw::properties::properties! {
            "link.output.port" => out_port.to_string(),
            "link.input.port" => in_port.to_string(),
        };
        let link: pw::link::Link = core
            .create_object("link-factory", &props)
            .map_err(op)?;
        links.push(link);
    }
    roundtrip_or_wait(mainloop, core, registry)?;
    if links.is_empty() {
        return Err(PwError::Operation("no ports to link".into()));
    }
    Ok(links)
}

#[derive(Debug, Clone, Copy)]
enum PortSide {
    Input,
    Output,
}

/// One port of interest for linking.
#[derive(Debug)]
struct PortRef {
    id: u32,
    monitor: bool,
}

/// Roundtrips until `node` has at least one port, or the attempt budget runs
/// out. Stream ports appear asynchronously after `connect`.
fn wait_ports(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    node: u32,
    rounds: usize,
) -> Result<Vec<PortRef>, PwError> {
    for _ in 0..rounds {
        let ports = list_node_ports(mainloop, core, registry, node)?;
        if !ports.is_empty() {
            return Ok(ports);
        }
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(10)));
    }
    Ok(Vec::new())
}

fn list_node_ports(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    node: u32,
) -> Result<Vec<PortRef>, PwError> {
    let found = list_ports(mainloop, core, registry)?;
    Ok(found
        .into_iter()
        .filter(|p| p.node_id == node)
        .map(|p| PortRef {
            id: p.id,
            monitor: p.monitor,
        })
        .collect())
}

fn roundtrip_or_wait(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
) -> Result<(), PwError> {
    let _ = registry;
    crate::session::roundtrip(mainloop, core)
}

/// Serializes the f32/48 kHz/stereo format param. Callers build the `Pod`
/// from the returned bytes in the same statement as `connect`, keeping the
/// borrow valid.
pub(crate) fn audio_format_param() -> Result<Vec<u8>, PwError> {
    let mut info = pw::spa::param::audio::AudioInfoRaw::new();
    info.set_format(pw::spa::param::audio::AudioFormat::F32LE);
    info.set_rate(STREAM_RATE);
    info.set_channels(STREAM_CHANNELS);
    let obj = pw::spa::pod::Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: pw::spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(obj),
    )
    .map_err(|e| PwError::Operation(format!("format pod: {e:?}")))?
    .0
    .into_inner();
    Ok(bytes)
}

/// Creates the monitor capture for one bus sink.
pub(crate) fn create_monitor(
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    mainloop: &pw::main_loop::MainLoopRc,
    instance: &str,
    target: BusTarget,
    sink_node_id: u32,
    media: MediaRegistry,
) -> Result<MonitorHandle, PwError> {
    let name = format!("L3O Mon {}", target.name());
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::NODE_NAME => name.as_str(),
        *pw::keys::NODE_DESCRIPTION => name.as_str(),
        *pw::keys::TARGET_OBJECT => sink_node_id.to_string(),
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        tags::INSTANCE => instance,
        tags::BUS => target.bus_tag(),
    };
    let stream = pw::stream::StreamBox::new(core, &name, props).map_err(op)?;

    let bus = target;
    let listener = stream
        .add_local_listener()
        .process(move |stream, _| {
            while let Some(buffer) = stream.dequeue_buffer() {
                let datas = buffer.datas();
                let Some(data) = datas.first() else { continue };
                let Some(raw) = data.data() else { continue };
                let size = (data.chunk().size() as usize).min(raw.len());
                let frames = size / (std::mem::size_of::<f32>() * STREAM_CHANNELS as usize);
                if frames == 0 {
                    continue;
                }
                let mut samples = Vec::with_capacity(frames * STREAM_CHANNELS as usize);
                for c in raw[..frames * 8].chunks_exact(4) {
                    samples.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                }
                media.push_capture(
                    bus,
                    CaptureChunk {
                        samples,
                        channels: STREAM_CHANNELS as usize,
                        rate: STREAM_RATE,
                    },
                );
                // Returning the buffer to the pool happens on drop.
            }
        })
        .register()
        .map_err(op)?;

    let format_bytes = audio_format_param()?;
    let mut params = [
        Pod::from_bytes(&format_bytes).ok_or_else(|| PwError::Operation("pod".into()))?,
    ];
    stream
        .connect(
            pw::spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(op)?;

    let node_id = find_node_id(mainloop, core, registry, &name, instance)?;
    let links = link_nodes(
        core,
        registry,
        mainloop,
        node_id,
        PortSide::Input,
        sink_node_id,
        true,
    )?;

    Ok(MonitorHandle {
        target,
        stream,
        _listener: listener,
        links,
    })
}

/// Creates the `L3O Stream` playback stream into the stream sink.
pub(crate) fn create_stream_out(
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    mainloop: &pw::main_loop::MainLoopRc,
    instance: &str,
    stream_sink_id: u32,
    media: MediaRegistry,
) -> Result<StreamOutHandle, PwError> {
    let name = "L3O Stream Out";
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::NODE_NAME => name,
        *pw::keys::NODE_DESCRIPTION => name,
        *pw::keys::TARGET_OBJECT => stream_sink_id.to_string(),
        tags::INSTANCE => instance,
        tags::BUS => tags::bus_tag(BusTarget::Stream),
    };
    let stream = pw::stream::StreamBox::new(core, name, props).map_err(op)?;

    let underruns = Arc::new(AtomicU64::new(0));
    let underruns_cb = Arc::clone(&underruns);
    let pending: Rc<RefCell<Vec<f32>>> = Rc::new(RefCell::new(Vec::with_capacity(
        8 * 128 * STREAM_CHANNELS as usize,
    )));
    let pending_cb = Rc::clone(&pending);

    let listener = stream
        .add_local_listener()
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else { return };
            let Some(raw) = data.data() else { return };
            let frames = raw.len() / 8;
            if frames == 0 {
                return;
            }

            let mut pending = pending_cb.borrow_mut();
            let mut written = 0usize;
            while written < frames {
                if pending.is_empty() {
                    match media.pop_stream_out() {
                        Some(chunk) => {
                            pending.extend_from_slice(&chunk.samples);
                            // Bound the staging; a huge backlog means the
                            // engine ran far ahead and we drop the excess.
                            let cap = 8 * 128 * STREAM_CHANNELS as usize;
                            if pending.len() > cap {
                                pending.drain(..pending.len() - cap);
                                underruns_cb.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        None => {
                            underruns_cb.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                let take = (frames - written).min(pending.len() / 2);
                if take == 0 {
                    break;
                }
                for i in 0..take * 2 {
                    raw[(written * 2 + i) * 4..(written * 2 + i + 1) * 4]
                        .copy_from_slice(&pending[i * 4..i * 4 + 4]);
                }
                pending.drain(..take * 2);
                written += take;
            }
            for c in raw[written * 8..].chunks_exact_mut(4) {
                c.copy_from_slice(&0.0f32.to_le_bytes());
            }

            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 8;
            *chunk.size_mut() = (frames * 8) as u32;
        })
        .register()
        .map_err(op)?;

    let format_bytes = audio_format_param()?;
    let mut params = [
        Pod::from_bytes(&format_bytes).ok_or_else(|| PwError::Operation("pod".into()))?,
    ];
    stream
        .connect(
            pw::spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(op)?;

    let node_id = find_node_id(mainloop, core, registry, name, instance)?;
    let links = link_nodes(
        core,
        registry,
        mainloop,
        node_id,
        PortSide::Output,
        stream_sink_id,
        false,
    )?;

    Ok(StreamOutHandle {
        stream,
        _listener: listener,
        links,
        underruns,
    })
}

/// Finds the just-created stream's node id by its unique name + instance tag.
fn find_node_id(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    name: &str,
    instance: &str,
) -> Result<u32, PwError> {
    for _ in 0..PORT_WAIT_ROUNDS {
        let nodes = crate::session::list_nodes(mainloop, core, registry)?;
        if let Some(node) = nodes
            .iter()
            .find(|n| n.name == name && n.instance.as_deref() == Some(instance))
        {
            return Ok(node.id);
        }
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(10)));
    }
    Err(PwError::NodeLost)
}

fn op(e: pw::Error) -> PwError {
    PwError::Operation(e.to_string())
}
