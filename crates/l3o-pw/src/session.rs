//! The PipeWire session: one main-loop thread owns every PipeWire object.
//! Callers talk to it through blocking request/response commands, so the
//! rest of the daemon never touches PipeWire APIs directly.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use pipewire as pw;
use pw::types::ObjectType;

use crate::nodes::{BusTarget, NodeInfo, SinkInfo, SinkState};
use crate::tags;
use crate::{ALL_TARGETS, PwError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

enum Command {
    EnsureSinks {
        instance: String,
        reply: std_mpsc::Sender<Result<Vec<SinkInfo>, PwError>>,
    },
    ListNodes {
        reply: std_mpsc::Sender<Result<Vec<NodeInfo>, PwError>>,
    },
    Cleanup {
        instance: String,
        reply: std_mpsc::Sender<Result<u32, PwError>>,
    },
    ListPorts {
        reply: std_mpsc::Sender<Result<Vec<PortInfo>, PwError>>,
    },
    /// Test-only: an untagged sink with a colliding name.
    ForeignSink {
        name: String,
        reply: std_mpsc::Sender<Result<(), PwError>>,
    },
    Shutdown,
}

/// Direction of a PipeWire port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortDirection {
    In,
    Out,
}

impl std::fmt::Display for PortDirection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PortDirection::In => write!(f, "in"),
            PortDirection::Out => write!(f, "out"),
        }
    }
}

/// One port of a node (audio ports in v1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortInfo {
    pub id: u32,
    pub node_id: u32,
    pub direction: PortDirection,
    pub name: String,
    /// True for a sink's monitor feed ports.
    pub monitor: bool,
    /// All properties, for diagnostics and policy.
    pub raw: String,
}

/// Handle to a PipeWire session running on its own thread.
#[derive(Debug)]
pub struct PwSession {
    tx: std_mpsc::SyncSender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl PwSession {
    /// Connects to the user's PipeWire daemon. Returns `PwError::Unavailable`
    /// when no daemon socket exists — an expected state, not a failure.
    pub fn connect() -> Result<Self, PwError> {
        let (tx, rx) = std_mpsc::sync_channel::<Command>(16);
        let (ready_tx, ready_rx) = std_mpsc::channel::<Result<(), PwError>>();

        let thread = std::thread::Builder::new()
            .name("l3o-pipewire".into())
            .spawn(move || thread_main(ready_tx, rx))
            .map_err(|e| PwError::Operation(format!("cannot spawn thread: {e}")))?;

        match ready_rx.recv_timeout(CONNECT_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = tx.send(Command::Shutdown);
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = tx.send(Command::Shutdown);
                Err(PwError::Timeout)
            }
        }
    }

    fn request<T>(
        &self,
        build: impl FnOnce(std_mpsc::Sender<Result<T, PwError>>) -> Command,
    ) -> Result<T, PwError> {
        let (reply, rx) = std_mpsc::channel();
        self.tx
            .send(build(reply))
            .map_err(|_| PwError::Operation("pipewire thread is gone".into()))?;
        rx.recv_timeout(COMMAND_TIMEOUT)
            .map_err(|_| PwError::Timeout)?
    }

    /// Idempotently creates (or reuses) all seven owned sinks.
    pub fn ensure_sinks(&self, instance: &str) -> Result<Vec<SinkInfo>, PwError> {
        self.request(|reply| Command::EnsureSinks {
            instance: instance.to_string(),
            reply,
        })
    }

    /// Enumerates all nodes (owned and foreign).
    pub fn list_nodes(&self) -> Result<Vec<NodeInfo>, PwError> {
        self.request(|reply| Command::ListNodes { reply })
    }

    /// Destroys every node owned by `instance`. Returns how many were
    /// removed. Foreign nodes are never touched.
    pub fn cleanup(&self, instance: &str) -> Result<u32, PwError> {
        self.request(|reply| Command::Cleanup {
            instance: instance.to_string(),
            reply,
        })
    }

    /// Enumerates all ports.
    pub fn list_ports(&self) -> Result<Vec<PortInfo>, PwError> {
        self.request(|reply| Command::ListPorts { reply })
    }

    /// Test-only: creates a sink with a name that looks like ours but carries
    /// no `l3o.*` tags, so suite cleanup can prove it never touches foreign
    /// nodes. Public only because integration tests live outside the crate.
    #[doc(hidden)]
    pub fn create_foreign_sink(&self, name: &str) -> Result<(), PwError> {
        self.request(|reply| Command::ForeignSink {
            name: name.to_string(),
            reply,
        })
    }
}

impl Drop for PwSession {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Everything below runs on the PipeWire main-loop thread.
// ---------------------------------------------------------------------------

fn thread_main(ready: std_mpsc::Sender<Result<(), PwError>>, rx: std_mpsc::Receiver<Command>) {
    pw::init();

    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(l) => l,
        Err(e) => {
            let _ = ready.send(Err(PwError::Operation(format!(
                "cannot create mainloop: {e}"
            ))));
            return;
        }
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(PwError::Operation(format!(
                "cannot create context: {e}"
            ))));
            return;
        }
    };
    // An absent daemon makes connect_rc fail: that is `Unavailable`.
    let core = match context.connect_rc(None) {
        Ok(c) => c,
        Err(_) => {
            let _ = ready.send(Err(PwError::Unavailable));
            return;
        }
    };
    let registry = match core.get_registry_rc() {
        Ok(r) => r,
        Err(e) => {
            let _ = ready.send(Err(PwError::Operation(format!("cannot get registry: {e}"))));
            return;
        }
    };
    // The server announces the existing graph exactly once, when the client
    // binds the registry. A listener registered later gets no replay, so the
    // cache listener must exist before the first dispatch and everything
    // announced so far must be drained into it now.
    let cache = RegistryCache::install(&registry);
    if let Err(e) = roundtrip(&mainloop, &core) {
        let _ = ready.send(Err(e));
        return;
    }
    let _ = ready.send(Ok(()));

    // Bridge std commands into the main loop via a PipeWire channel: the
    // loop wakes the moment a command arrives. The callback only STAGES the
    // command and quits the loop; commands are executed below, between
    // run() cycles. This matters: the handlers run roundtrips, and a
    // roundtrip nested inside a dispatch callback (iterate() re-entered
    // from within the loop's own dispatch) receives core `done` events but
    // never registry `global` events — the client sees an empty graph.
    let (pw_tx, pw_rx) = pw::channel::channel::<Command>();
    std::thread::spawn(move || {
        while let Ok(cmd) = rx.recv() {
            if pw_tx.send(cmd).is_err() {
                return;
            }
        }
    });

    let staged: Rc<RefCell<Vec<Command>>> = Rc::new(RefCell::new(Vec::new()));
    // Test-only foreign nodes: the creation proxy must stay alive.
    let foreign_keepalive: Rc<RefCell<Vec<pw::node::Node>>> = Rc::new(RefCell::new(Vec::new()));
    let _attached = pw_rx.attach(mainloop.loop_(), {
        let staged = staged.clone();
        let mainloop = mainloop.clone();
        move |cmd| {
            staged.borrow_mut().push(cmd);
            mainloop.quit();
        }
    });

    // Each run() cycle dispatches whatever the channel delivered, then
    // returns via quit(); the batch executes at top level, where roundtrip
    // iterate() calls deliver registry events correctly.
    loop {
        mainloop.run();
        let batch = std::mem::take(&mut *staged.borrow_mut());
        for cmd in batch {
            match cmd {
                Command::Shutdown => return,
                Command::EnsureSinks { instance, reply } => {
                    let result = ensure_sinks(&mainloop, &core, &cache, &instance);
                    let _ = reply.send(result);
                }
                Command::ListNodes { reply } => {
                    let _ = reply.send(list_nodes(&mainloop, &core, &cache));
                }
                Command::Cleanup { instance, reply } => {
                    let _ = reply.send(cleanup(&mainloop, &core, &cache, &instance));
                }
                Command::ListPorts { reply } => {
                    let _ = reply.send(list_ports(&mainloop, &core, &cache));
                }
                Command::ForeignSink { name, reply } => {
                    let result = create_foreign(&core, &name).map(|node| {
                        // Keep the creating proxy alive for the session.
                        foreign_keepalive.borrow_mut().push(node);
                        let _ = roundtrip(&mainloop, &core);
                    });
                    let _ = reply.send(result);
                }
            }
        }
    }
}

/// Roundtrip sequence counter. A unique seq per roundtrip matters: with a
/// constant seq (e.g. 0) any earlier, still-in-flight `done` satisfies the
/// wait and the loop returns before the server processed our requests.
static NEXT_SYNC_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// Runs one roundtrip so pending events (including our own object
/// creations) are processed by the server. Iterates the underlying loop
/// directly: `mainloop.run()` may only be entered once per quit cycle.
fn roundtrip(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> Result<(), PwError> {
    // The done event carries (object-id, seq); the seq only counts when the
    // event is for the core itself. Comparing the wrong field deadlocks every
    // roundtrip (the classic pipewire-rs gotcha).
    let seq = NEXT_SYNC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0x7fff_ffff;
    let pending = core
        .sync(seq as i32)
        .map_err(|e| PwError::Operation(format!("sync failed: {e}")))?;
    let done = Rc::new(std::cell::Cell::new(false));
    let done_clone = done.clone();
    let _listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                done_clone.set(true);
            }
        })
        .register();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done.get() {
        if std::time::Instant::now() > deadline {
            return Err(PwError::Timeout);
        }
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
    }
    Ok(())
}

struct FoundNode {
    info: NodeInfo,
    /// Bound proxy: carries the info listener and destroys the node.
    bound: Option<pw::node::Node>,
    /// Creation proxy of a node we made: keeps the server object alive.
    creator: Option<pw::node::Node>,
    /// Registry globals only carry a summary; the full properties (and our
    /// `l3o.*` tags) arrive in the node's `info` event.
    _listener: Option<pw::node::NodeListener>,
}

/// Merges the full node properties into the cached summary.
///
/// Absent keys never clear cached data: a node re-announces its `info` after
/// activation and those later events may omit the custom `l3o.*` tags, which
/// would otherwise make an owned sink look foreign (and break the shutdown
/// cleanup and stale-node replacement).
fn merge_node_props(info: &mut NodeInfo, props: &pw::spa::utils::dict::DictRef) {
    if let Some(name) = props.get("node.name") {
        info.name = name.to_string();
    }
    if let Some(class) = props.get("media.class") {
        info.media_class = Some(class.to_string());
    }
    if let Some(instance) = props.get(tags::INSTANCE) {
        info.instance = Some(instance.to_string());
    }
    if let Some(bus) = props.get(tags::BUS).and_then(tags::from_bus_tag) {
        info.bus = Some(bus);
    }
}

/// Persistent registry cache.
///
/// PipeWire announces the existing graph **once**, when the client binds the
/// registry; a listener added afterwards gets no replay. A per-command
/// listener (the original implementation) therefore saw an empty graph, which
/// surfaced as `NodeLost` right after creating a sink. One listener lives for
/// the whole session and keeps this map current instead.
struct RegistryCache {
    nodes: Rc<RefCell<HashMap<u32, FoundNode>>>,
    ports: Rc<RefCell<HashMap<u32, PortInfo>>>,
    /// Dropping the listener would stop the callbacks, so it lives here.
    _listener: pw::registry::Listener,
}

impl RegistryCache {
    /// Installs the listener. Call once, before the first dispatch.
    fn install(registry: &pw::registry::RegistryRc) -> Self {
        let nodes: Rc<RefCell<HashMap<u32, FoundNode>>> = Rc::new(RefCell::new(HashMap::new()));
        let ports: Rc<RefCell<HashMap<u32, PortInfo>>> = Rc::new(RefCell::new(HashMap::new()));
        let registry_clone = registry.clone();
        let node_cache = nodes.clone();
        let port_cache = ports.clone();

        let listener = registry
            .add_listener_local()
            .global(move |global| match global.type_ {
                ObjectType::Node => {
                    let Some(props) = global.props else { return };
                    let info = NodeInfo {
                        id: global.id,
                        name: props.get("node.name").unwrap_or("").to_string(),
                        media_class: props.get("media.class").map(str::to_string),
                        instance: props.get(tags::INSTANCE).map(str::to_string),
                        bus: props.get(tags::BUS).and_then(tags::from_bus_tag),
                    };
                    // Our own sinks are the only ones we need the full
                    // properties for; binding every node in the graph would
                    // be wasted work.
                    let ours = info.name.starts_with("L3O")
                        && info
                            .media_class
                            .as_deref()
                            .is_some_and(|c| c.starts_with("Audio/"));
                    let bound = if ours {
                        registry_clone.bind::<pw::node::Node, _>(global).ok()
                    } else {
                        None
                    };
                    let listener = bound.as_ref().map(|node| {
                        let cache = node_cache.clone();
                        let id = global.id;
                        node.add_listener_local()
                            .info(move |info| {
                                let Some(props) = info.props() else { return };
                                if let Some(found) = cache.borrow_mut().get_mut(&id) {
                                    merge_node_props(&mut found.info, props);
                                }
                            })
                            .register()
                    });
                    node_cache.borrow_mut().insert(
                        global.id,
                        FoundNode {
                            info,
                            bound,
                            creator: None,
                            _listener: listener,
                        },
                    );
                }
                ObjectType::Port => {
                    let Some(props) = global.props else { return };
                    let Some(node_id) = props.get("node.id").and_then(|v| v.parse::<u32>().ok())
                    else {
                        return;
                    };
                    let direction = match props.get("port.direction") {
                        Some("out") => PortDirection::Out,
                        _ => PortDirection::In,
                    };
                    let mut raw = String::new();
                    for (k, v) in props.iter() {
                        raw.push_str(&format!("{k}={v} "));
                    }
                    port_cache.borrow_mut().insert(
                        global.id,
                        PortInfo {
                            id: global.id,
                            node_id,
                            direction,
                            name: props.get("port.name").unwrap_or("").to_string(),
                            monitor: props.get("port.monitor") == Some("true"),
                            raw,
                        },
                    );
                }
                _ => {}
            })
            .global_remove({
                let nodes = nodes.clone();
                let ports = ports.clone();
                move |id| {
                    nodes.borrow_mut().remove(&id);
                    ports.borrow_mut().remove(&id);
                }
            })
            .register();

        Self {
            nodes,
            ports,
            _listener: listener,
        }
    }

    fn infos(&self) -> Vec<NodeInfo> {
        self.nodes
            .borrow()
            .values()
            .map(|found| found.info.clone())
            .collect()
    }

    fn port_infos(&self) -> Vec<PortInfo> {
        self.ports.borrow().values().cloned().collect()
    }

    /// Attaches the creation proxy of a node we just created, so the server
    /// object stays alive while this client is connected.
    fn attach_proxy(&self, id: u32, proxy: pw::node::Node) {
        if let Some(found) = self.nodes.borrow_mut().get_mut(&id) {
            found.creator = Some(proxy);
        }
    }

    /// Removes and returns a proxy of an owned node, for destruction.
    fn take_owned(&self, id: u32) -> Option<pw::node::Node> {
        let mut nodes = self.nodes.borrow_mut();
        let found = nodes.remove(&id)?;
        found.bound.or(found.creator)
    }
}

fn create_sink(
    core: &pw::core::CoreRc,
    target: BusTarget,
    instance: &str,
) -> Result<pw::node::Node, PwError> {
    let props = pw::properties::properties! {
        "factory.name" => "support.null-audio-sink",
        *pw::keys::NODE_NAME => target.name(),
        *pw::keys::NODE_DESCRIPTION => target.name(),
        *pw::keys::MEDIA_CLASS => "Audio/Sink",
        "audio.position" => "FL,FR",
        *pw::keys::NODE_VIRTUAL => "true",
        // The daemon captures the bus from these monitor ports; keep the tap
        // independent from whatever volume the user sets in the mixer.
        "monitor.channel-volumes" => "false",
        // Never let WirePlumber pick a bus sink as the system default.
        "priority.session" => "0",
        tags::INSTANCE => instance,
        tags::BUS => target.bus_tag(),
    };
    // `adapter` wraps the null sink in an audio adapter. That is what adds the
    // monitor output ports (captured per bus) and the `Props` handling behind
    // volume/mute, i.e. what makes the node a real sink for the desktop mixer.
    // A bare `spa-node-factory` node has neither: zero output ports and no
    // volume parameter (it reads as 0 % and muted).
    //
    // The returned proxy id is client-side; the server global id is different
    // (see `ensure_sinks`, which matches the node by name).
    match core.create_object("adapter", &props) {
        Ok(proxy) => Ok(proxy),
        Err(err) => {
            // Headless test daemons do not load `module-adapter`; the bare
            // node is enough to exercise ownership and the lifecycle there.
            tracing::debug!(%err, bus = target.bus_tag(), "no adapter factory; creating a bare sink node");
            core.create_object("spa-node-factory", &props).map_err(op)
        }
    }
}

fn create_foreign(core: &pw::core::CoreRc, name: &str) -> Result<pw::node::Node, PwError> {
    let props = pw::properties::properties! {
        "factory.name" => "support.null-audio-sink",
        *pw::keys::NODE_NAME => name,
        *pw::keys::NODE_DESCRIPTION => name,
        *pw::keys::MEDIA_CLASS => "Audio/Sink",
    };
    core.create_object("spa-node-factory", &props).map_err(op)
}

fn destroy_owned(core: &pw::core::CoreRc, cache: &RegistryCache, id: u32) -> Result<(), PwError> {
    let proxy = cache
        .take_owned(id)
        .ok_or_else(|| PwError::Operation(format!("node {id} is not bound")))?;
    core.destroy_object(proxy).map_err(op)?;
    Ok(())
}

fn list_nodes(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    cache: &RegistryCache,
) -> Result<Vec<NodeInfo>, PwError> {
    roundtrip(mainloop, core)?;
    Ok(cache.infos())
}

fn ensure_sinks(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    cache: &RegistryCache,
    instance: &str,
) -> Result<Vec<SinkInfo>, PwError> {
    let mut results = Vec::new();

    for target in ALL_TARGETS {
        // Flush whatever the server already announced into the cache.
        roundtrip(mainloop, core)?;
        let existing = cache.infos();
        let owned = existing
            .iter()
            .find(|n| n.bus == Some(target) && n.instance.as_deref() == Some(instance));
        if let Some(node) = owned {
            results.push(SinkInfo {
                target,
                node_id: node.id,
                name: node.name.clone(),
                state: SinkState::Reused,
            });
            continue;
        }

        // Stale L3O-owned node from a previous instance: replace it. This is
        // the approved cleanup policy for our own leftovers.
        let stale: Vec<u32> = existing
            .iter()
            .filter(|n| n.bus == Some(target) && n.is_owned())
            .map(|n| n.id)
            .collect();
        let had_stale = !stale.is_empty();
        for id in stale {
            destroy_owned(core, cache, id)?;
        }
        if had_stale {
            roundtrip(mainloop, core)?;
        }

        let proxy = create_sink(core, target, instance)?;
        // First roundtrip: the global is announced and its bind is issued.
        roundtrip(mainloop, core)?;
        // Global ids are server-side; the proxy id is client-side. Match the
        // node we just made by name, then keep its creation proxy alive —
        // dropping it would destroy the server object.
        let global_id = cache
            .infos()
            .into_iter()
            .find(|n| {
                n.name == target.name()
                    && n.media_class
                        .as_deref()
                        .is_some_and(|c| c.starts_with("Audio/"))
            })
            .map(|n| n.id)
            .ok_or(PwError::NodeLost)?;
        cache.attach_proxy(global_id, proxy);
        // Second roundtrip: the node `info` event with the full properties
        // (including our ownership tags) is dispatched into the cache.
        roundtrip(mainloop, core)?;
        let node = cache
            .infos()
            .into_iter()
            .find(|n| n.bus == Some(target) && n.instance.as_deref() == Some(instance))
            .ok_or(PwError::NodeLost)?;
        results.push(SinkInfo {
            target,
            node_id: node.id,
            name: node.name,
            state: SinkState::Created,
        });
    }

    Ok(results)
}

fn cleanup(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    cache: &RegistryCache,
    instance: &str,
) -> Result<u32, PwError> {
    roundtrip(mainloop, core)?;
    let infos = cache.infos();
    let owned: Vec<u32> = infos
        .iter()
        .filter(|n| n.instance.as_deref() == Some(instance))
        .map(|n| n.id)
        .collect();
    tracing::debug!(
        nodes = infos.len(),
        owned = owned.len(),
        instance,
        "cleanup scan"
    );
    let count = owned.len() as u32;
    for id in owned {
        destroy_owned(core, cache, id)?;
    }
    if count > 0 {
        roundtrip(mainloop, core)?;
    }
    Ok(count)
}

fn list_ports(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    cache: &RegistryCache,
) -> Result<Vec<PortInfo>, PwError> {
    roundtrip(mainloop, core)?;
    Ok(cache.port_infos())
}

fn op(e: pw::Error) -> PwError {
    PwError::Operation(e.to_string())
}
