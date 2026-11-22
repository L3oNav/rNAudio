//! P3.1 acceptance: idempotent owned-sink creation, restart/cleanup that
//! touches only our nodes, explicit states for duplicates/stale/foreign and
//! PipeWire absence.

mod harness;

use harness::HeadlessPipeWire;
use l3o_pw::{PwError, PwSession, SinkState};

fn instance(tag: &str) -> String {
    format!("test-instance-{tag}")
}

#[test]
fn creates_all_seven_sinks_and_is_idempotent() {
    let Some(_pw) = HeadlessPipeWire::start() else {
        eprintln!("SKIP: pipewire binary not available");
        return;
    };
    let session = PwSession::connect().expect("connect");
    let first = session.ensure_sinks(&instance("a")).expect("ensure");
    assert_eq!(first.len(), 7);
    assert!(
        first.iter().all(|s| s.state == SinkState::Created),
        "first ensure must create everything"
    );

    let second = session.ensure_sinks(&instance("a")).expect("re-ensure");
    assert!(
        second.iter().all(|s| s.state == SinkState::Reused),
        "second ensure must reuse: {second:?}"
    );
    assert_eq!(
        first
            .iter()
            .map(|s| s.node_id)
            .collect::<Vec<_>>(),
        second
            .iter()
            .map(|s| s.node_id)
            .collect::<Vec<_>>(),
        "ids must be stable across idempotent ensures"
    );
}

#[test]
fn cleanup_removes_only_owned_nodes() {
    let Some(_pw) = HeadlessPipeWire::start() else {
        eprintln!("SKIP: pipewire binary not available");
        return;
    };
    let session = PwSession::connect().expect("connect");
    let inst = instance("b");
    session.ensure_sinks(&inst).expect("ensure");

    // A foreign sink with a colliding name and no l3o tags.
    let runtime_dir = _pw.runtime_dir.clone();
    create_foreign_sink(&runtime_dir);

    let before = session.list_nodes().expect("list");
    let removed = session.cleanup(&inst).expect("cleanup");
    assert_eq!(removed, 7, "exactly our seven sinks go away");
    let after = session.list_nodes().expect("list after");

    let foreign_survived = after.iter().any(|n| n.name == "L3O Game");
    assert!(foreign_survived, "foreign node must survive cleanup");
    let owned_left = after
        .iter()
        .filter(|n| n.instance.is_some())
        .count();
    assert_eq!(owned_left, 0, "no owned nodes may remain");
    assert!(
        before.iter().any(|n| n.name == "L3O-Test-Driver"),
        "the config's dummy driver is foreign and must be listed"
    );
}

#[test]
fn stale_owned_nodes_from_other_instances_are_replaced() {
    let Some(_pw) = HeadlessPipeWire::start() else {
        eprintln!("SKIP: pipewire binary not available");
        return;
    };
    let session = PwSession::connect().expect("connect");
    let old = instance("old");
    session.ensure_sinks(&old).expect("old ensure");

    let new = instance("new");
    let replaced = session.ensure_sinks(&new).expect("new ensure");
    assert!(
        replaced.iter().all(|s| s.state == SinkState::Created),
        "a new instance must replace stale owned nodes"
    );

    let nodes = session.list_nodes().expect("list");
    let stale = nodes
        .iter()
        .filter(|n| n.instance.as_deref() == Some(old.as_str()))
        .count();
    assert_eq!(stale, 0, "stale instance nodes must be gone");
    let fresh = nodes
        .iter()
        .filter(|n| n.instance.as_deref() == Some(new.as_str()))
        .count();
    assert_eq!(fresh, 7);
}

#[test]
fn pipewire_absence_is_an_explicit_state() {
    // Env mutation is process-wide, so the check re-runs this test in a
    // child process pointed at an empty runtime dir.
    if std::env::var_os("L3O_ABSENCE_CHILD").is_some() {
        std::process::exit(absence_check());
    }
    let runtime = std::env::temp_dir().join(format!(
        "l3o-pw-absent-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&runtime).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "pipewire_absence_is_an_explicit_state",
            "--exact",
            "--nocapture",
        ])
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("L3O_ABSENCE_CHILD", "1")
        .status()
        .expect("spawn child");
    let _ = std::fs::remove_dir_all(&runtime);
    assert!(status.success(), "child absence check failed");
}

/// Child-process entry: connect against an empty runtime dir and exit 0 on
/// `Unavailable`.
fn absence_check() -> i32 {
    match PwSession::connect() {
        Err(PwError::Unavailable) => 0,
        other => {
            eprintln!("expected Unavailable, got {other:?}");
            1
        }
    }
}

/// Creates a foreign `L3O Game` node (no l3o tags) via pw-cli when present.
fn create_foreign_sink(runtime_dir: &std::path::Path) {
    let Ok(which) = std::process::Command::new("which")
        .arg("pw-cli")
        .output()
    else {
        return;
    };
    let path = String::from_utf8_lossy(&which.stdout).trim().to_string();
    if path.is_empty() {
        return;
    }
    let make_node = format!(
        "s = pw.create('spa-node-factory', {{ 'factory.name': 'support/null-audio-sink', \
         'node.name': 'L3O Game', 'media.class': 'Audio/Sink' }})"
    );
    let _ = std::process::Command::new(path)
        .args(["-m", &make_node])
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .output();
    std::thread::sleep(std::time::Duration::from_millis(300));
}
