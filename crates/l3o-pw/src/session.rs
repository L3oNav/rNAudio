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
use pw::proxy::ProxyT;
use pw::types::ObjectType;

use crate::nodes::{BusTarget, NodeInfo, SinkInfo, SinkState};
use crate::tags;
use crate::{ALL_TARGETS, PwError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

// Keeps created-node proxies alive for the session (dropping a proxy
// without linger would destroy the node on the server).
thread_local! {
    static NODE_PROXIES: RefCell<HashMap<u32, pw::node::Node>> = RefCell::new(HashMap::new());
}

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
                    let result = ensure_sinks(&mainloop, &core, &registry, &instance);
                    let _ = reply.send(result);
                }
                Command::ListNodes { reply } => {
                    let _ = reply.send(list_nodes(&mainloop, &core, &registry));
                }
                Command::Cleanup { instance, reply } => {
                    let _ = reply.send(cleanup(&mainloop, &core, &registry, &instance));
                }
                Command::ListPorts { reply } => {
                    let _ = reply.send(list_ports(&mainloop, &core, &registry));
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
    /// Bound proxy for owned nodes; used to destroy them.
    proxy: Option<pw::node::Node>,
}

fn find_nodes(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
) -> Result<Vec<FoundNode>, PwError> {
    let found: Rc<RefCell<Vec<FoundNode>>> = Rc::new(RefCell::new(Vec::new()));
    let found_clone = found.clone();
    let registry_clone = registry.clone();
    let listener = registry
        .add_listener_local()
        .global(move |global| {
            if global.type_ != ObjectType::Node {
                return;
            }
            let Some(props) = global.props else { return };
            let name = props.get("node.name").unwrap_or("").to_string();
            let media_class = props.get("media.class").map(str::to_string);
            let instance = props.get(tags::INSTANCE).map(str::to_string);
            let bus = props.get(tags::BUS).and_then(tags::from_bus_tag);
            let info = NodeInfo {
                id: global.id,
                name,
                media_class,
                bus,
                instance: instance.clone(),
            };
            // Bind owned nodes so we can destroy them; foreign nodes stay
            // untouched and unbound.
            let proxy = if info.is_owned() {
                registry_clone.bind::<pw::node::Node, _>(global).ok()
            } else {
                None
            };
            found_clone.borrow_mut().push(FoundNode { info, proxy });
        })
        .register();
    roundtrip(mainloop, core)?;
    drop(listener);
    let found = Rc::try_unwrap(found)
        .map(|c| c.into_inner())
        .unwrap_or_default();
    Ok(found)
}

fn create_sink(core: &pw::core::CoreRc, target: BusTarget, instance: &str) -> Result<u32, PwError> {
    let props = pw::properties::properties! {
        "factory.name" => "support.null-audio-sink",
        *pw::keys::NODE_NAME => target.name(),
        *pw::keys::NODE_DESCRIPTION => target.name(),
        *pw::keys::MEDIA_CLASS => "Audio/Sink",
        tags::INSTANCE => instance,
        tags::BUS => target.bus_tag(),
    };
    let node: pw::node::Node = core.create_object("spa-node-factory", &props).map_err(op)?;
    let id = node.upcast_ref().id();
    NODE_PROXIES.with(|map| map.borrow_mut().insert(id, node));
    Ok(id)
}

fn destroy_owned(core: &pw::core::CoreRc, info: FoundNode) -> Result<(), PwError> {
    let Some(proxy) = info.proxy else {
        return Err(PwError::Operation(format!(
            "node {} is not bound",
            info.info.id
        )));
    };
    NODE_PROXIES.with(|map| map.borrow_mut().remove(&info.info.id));
    core_destroy_node(core, proxy);
    Ok(())
}

fn list_nodes(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
) -> Result<Vec<NodeInfo>, PwError> {
    Ok(find_nodes(mainloop, core, registry)?
        .into_iter()
        .map(|f| f.info)
        .collect())
}

fn ensure_sinks(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    instance: &str,
) -> Result<Vec<SinkInfo>, PwError> {
    let mut results = Vec::new();

    for target in ALL_TARGETS {
        let existing = find_nodes(mainloop, core, registry)?;
        let owned = existing
            .iter()
            .find(|n| n.info.bus == Some(target) && n.info.instance.as_deref() == Some(instance));
        if let Some(node) = owned {
            results.push(SinkInfo {
                target,
                node_id: node.info.id,
                name: node.info.name.clone(),
                state: SinkState::Reused,
            });
            continue;
        }

        // Stale L3O-owned node from a previous instance: replace it. This is
        // the approved cleanup policy for our own leftovers.
        let stale: Vec<FoundNode> = existing
            .into_iter()
            .filter(|n| n.info.bus == Some(target) && n.info.is_owned())
            .collect();
        let had_stale = !stale.is_empty();
        for node in stale {
            destroy_owned(core, node)?;
        }
        if had_stale {
            roundtrip(mainloop, core)?;
        }

        create_sink(core, target, instance)?;
        roundtrip(mainloop, core)?;
        let created = find_nodes(mainloop, core, registry)?;
        let node = created
            .iter()
            .find(|n| n.info.bus == Some(target) && n.info.instance.as_deref() == Some(instance))
            .ok_or(PwError::NodeLost)?;
        results.push(SinkInfo {
            target,
            node_id: node.info.id,
            name: node.info.name.clone(),
            state: SinkState::Created,
        });
    }

    Ok(results)
}

fn cleanup(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
    instance: &str,
) -> Result<u32, PwError> {
    let owned: Vec<FoundNode> = find_nodes(mainloop, core, registry)?
        .into_iter()
        .filter(|n| n.info.instance.as_deref() == Some(instance))
        .collect();
    let count = owned.len() as u32;
    for node in owned {
        destroy_owned(core, node)?;
    }
    if count > 0 {
        roundtrip(mainloop, core)?;
    }
    Ok(count)
}

fn core_destroy_node(core: &pw::core::CoreRc, proxy: pw::node::Node) {
    // Remote destruction goes through the core so the server removes the
    // object; the returned sync just acknowledges the request.
    let _ = core.destroy_object(proxy);
}

fn list_ports(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    registry: &pw::registry::RegistryRc,
) -> Result<Vec<PortInfo>, PwError> {
    let found: Rc<RefCell<Vec<PortInfo>>> = Rc::new(RefCell::new(Vec::new()));
    let found_clone = found.clone();
    let listener = registry
        .add_listener_local()
        .global(move |global| {
            if global.type_ != ObjectType::Port {
                return;
            }
            let Some(props) = global.props else { return };
            let node_id = props.get("node.id").and_then(|v| v.parse::<u32>().ok());
            let Some(node_id) = node_id else { return };
            let direction = match props.get("port.direction") {
                Some("out") => PortDirection::Out,
                _ => PortDirection::In,
            };
            let mut raw = String::new();
            for (k, v) in props.iter() {
                raw.push_str(&format!("{k}={v} "));
            }
            found_clone.borrow_mut().push(PortInfo {
                id: global.id,
                node_id,
                direction,
                name: props.get("port.name").unwrap_or("").to_string(),
                monitor: props.get("port.monitor") == Some("true"),
                raw,
            });
        })
        .register();
    roundtrip(mainloop, core)?;
    drop(listener);
    Ok(Rc::try_unwrap(found)
        .map(|c| c.into_inner())
        .unwrap_or_default())
}

fn op(e: pw::Error) -> PwError {
    PwError::Operation(e.to_string())
}
