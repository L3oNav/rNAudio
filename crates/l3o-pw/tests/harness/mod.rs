//! Headless PipeWire daemon for tests: a per-test temp runtime dir, a
//! minimal config with a null-audio dummy driver, and a spawned `pipewire`.
//! Tests skip (pass with a note) when the pipewire binary is missing.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub struct HeadlessPipeWire {
    process: Child,
    pub runtime_dir: PathBuf,
}

impl HeadlessPipeWire {
    /// Spawns a daemon; returns `None` (test should skip) when pipewire is
    /// not installed.
    pub fn start() -> Option<Self> {
        let binary = which_pipewire()?;
        let runtime_dir = std::env::temp_dir().join(format!(
            "l3o-pw-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&runtime_dir).ok()?;

        let config = runtime_dir.join("pipewire.conf");
        std::fs::write(&config, headless_config()).ok()?;

        let mut command = Command::new(&binary);
        command
            .arg("-c")
            .arg(&config)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("PIPEWIRE_RUNTIME_DIR", &runtime_dir)
            .env("HOME", &runtime_dir);
        for (key, value) in spa_env(&binary) {
            command.env(key, value);
        }
        let mut process = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;

        let socket = runtime_dir.join("pipewire-0");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if socket.exists() {
                return Some(Self {
                    process,
                    runtime_dir,
                });
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut err = process.stderr.take().expect("stderr pipe");
        let mut buf = String::new();
        let _ = err.read_to_string(&mut buf);
        let mut out = process.stdout.take().expect("stdout pipe");
        let mut obuf = String::new();
        let _ = out.read_to_string(&mut obuf);
        eprintln!("pipewire failed to start\nstdout:\n{obuf}\nstderr:\n{buf}");
        None
    }
}

impl Drop for HeadlessPipeWire {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.runtime_dir);
    }
}

/// The nix store ships libpipewire with a compiled-in module dir but SPA
/// plugins resolve through SPA_PLUGIN_DIR, which a spawned daemon does not
/// inherit in test environments.
fn spa_env(binary: &Path) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(prefix) = binary.parent().and_then(Path::parent) {
        let spa = prefix.join("lib/spa-0.2");
        if spa.is_dir() {
            env.push((
                "SPA_PLUGIN_DIR".to_string(),
                spa.to_string_lossy().into_owned(),
            ));
        }
        let modules = prefix.join("lib/pipewire-0.3");
        if modules.is_dir() {
            env.push((
                "PIPEWIRE_MODULE_DIR".to_string(),
                modules.to_string_lossy().into_owned(),
            ));
        }
    }
    env
}

fn which_pipewire() -> Option<PathBuf> {
    // nix develop puts it on PATH; fall back to common locations.
    if let Ok(path) = std::env::var("PIPEWIRE_BIN") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(output) = Command::new("which").arg("pipewire").output() {
        let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !s.is_empty() {
            return Some(PathBuf::from(s));
        }
    }
    for candidate in ["/run/current-system/sw/bin/pipewire", "/usr/bin/pipewire"] {
        let p = Path::new(candidate);
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// Minimal headless config: native protocol, client node, SPA factory, and
/// a null-audio dummy node that acts as the graph driver. `module-rt` is
/// omitted: headless it blocks ~25 s on a rtkit D-Bus call before later
/// modules (and the socket) appear, and null sinks need no realtime
/// scheduling. SPA config strings do not support comments, so keep this
/// string comment-free.
fn headless_config() -> &'static str {
    // Minimal config, but three things are NOT optional:
    // - `core.daemon = true` makes the core listen on the socket. Without
    //   it the daemon runs but never creates pipewire-0, and every test
    //   silently skips after the socket-wait timeout.
    // - module-access gives clients registry permissions; without it the
    //   registry hands out no globals and clients hang.
    // - module-link-factory lets the tests (and l3o-pw) create links on a
    //   session-manager-less daemon.
    // `module-rt` is omitted: headless it blocks ~25 s on a rtkit D-Bus
    // call before later modules (and the socket) appear, and null sinks
    // need no realtime scheduling. SPA config strings do not support
    // comments, so keep this string comment-free.
    r#"
context.properties = {
    core.daemon = true
    core.name = pipewire-0
    default.clock.rate = 48000
    default.clock.quantum = 128
    default.clock.min-quantum = 128
    default.clock.max-quantum = 128
    link.max-buffers = 16
}

context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}

context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-link-factory }
    { name = libpipewire-module-access }
]

context.objects = [
    { factory = spa-node-factory
      args = {
          factory.name = support.null-audio-sink
          node.name = "L3O-Test-Driver"
          node.description = "Headless test driver"
          media.class = "Audio/Sink"
          node.dummy = true
      }
    }
]
"#
}
