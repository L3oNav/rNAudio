//! Capture probe: opens one flexaudio source for five seconds and reports how
//! many chunks arrived and their peak level.
//!
//! Usage: `cargo run -p l3o-io --example capture_probe [sink node.name]`
//! With no argument it opens the default microphone.

fn main() {
    let sink = std::env::args().nth(1).filter(|arg| arg != "-");
    let seconds = std::env::args()
        .nth(2)
        .and_then(|arg| arg.parse::<u64>().ok())
        .unwrap_or(5);
    println!("pid={} source={sink:?}", std::process::id());
    let kind = match &sink {
        Some(_) => flexaudio::SourceKind::SystemLoopback,
        None => flexaudio::SourceKind::Mic,
    };
    let mut stream = flexaudio::open(flexaudio::StreamConfig {
        device_id: sink.clone(),
        kind,
        // Mirrors `run::start`: the system bus excludes us, sink taps do not.
        exclude_self: sink.is_none(),
        ..Default::default()
    })
    .expect("open source");
    stream.start().expect("start capture");

    let start = std::time::Instant::now();
    let mut chunks = 0u64;
    let mut frames = 0u64;
    let mut peak = 0f32;
    while start.elapsed() < std::time::Duration::from_secs(seconds) {
        match stream.poll_chunk() {
            Some(chunk) => {
                chunks += 1;
                frames += chunk.frames as u64;
                for sample in &chunk.data {
                    peak = peak.max(sample.abs());
                }
            }
            None => std::thread::sleep(std::time::Duration::from_millis(2)),
        }
    }
    println!("source={sink:?} chunks={chunks} frames={frames} peak={peak:.4}");
}
