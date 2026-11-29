//! `l3o` — diagnostic and control CLI.
//!
//! Discovery and smoke tests (`devices`, `processes`, `caps`, `tone`,
//! `latency`, `status`) run in-process against `l3o-io`. The `daemon`
//! subcommands send one IPC request over the control socket and print the
//! reply: `status`, `start`, `stop`, gains/sends/masters, and `shutdown`
//! (stops the engine, removes the virtual sinks and exits `l3od`).


use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "l3o",
    version,
    about = "L3O Audio — mixer, DSP and Streamer Mode routing",
    long_about = None
)]
struct Cli {
    /// Enable debug logging.
    #[arg(long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List output and capture devices.
    Devices,
    /// List processes that currently own an audio session.
    Processes,
    /// Print the capture backend capability snapshot.
    Caps,
    /// Play a test tone on an output device.
    Tone {
        /// Frequency in Hz.
        #[arg(long, default_value_t = 1000.0)]
        hz: f32,
        /// Duration in seconds.
        #[arg(long, default_value_t = 2.0)]
        secs: f32,
        /// Exact device name (see `l3o devices`).
        #[arg(long)]
        device: Option<String>,
    },
    /// Show output device format and estimated latency.
    Latency {
        /// Exact device name (see `l3o devices`).
        #[arg(long)]
        device: Option<String>,
    },
    /// Show the detected platform backend and daemon state.
    Status,
    /// Control the l3od daemon over its local socket.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Show daemon status.
    Status,
    /// Start the engine.
    Start,
    /// Stop the engine.
    Stop,
    /// Stop the engine, remove the `L3O …` sinks and exit the daemon.
    Shutdown,
    /// Set a bus gain/mute.
    SetBus {
        /// Bus ID (see `l3o devices` and the default layout).
        id: u32,
        /// Gain in dB.
        #[arg(long, default_value_t = 0.0)]
        gain_db: f32,
        /// Mute the bus.
        #[arg(long)]
        mute: bool,
    },
    /// Set a bus send.
    SetSend {
        /// Bus ID.
        id: u32,
        /// Mix: monitor or stream.
        #[arg(long, value_parser = ["monitor", "stream"])]
        mix: String,
        /// Send gain in dB.
        #[arg(long, default_value_t = 0.0)]
        gain_db: f32,
        /// Disable the send.
        #[arg(long)]
        off: bool,
    },
    /// Set master gains/mutes.
    SetMaster {
        #[arg(long, default_value_t = 0.0)]
        monitor_gain_db: f32,
        #[arg(long, default_value_t = 0.0)]
        stream_gain_db: f32,
        #[arg(long)]
        monitor_mute: bool,
        #[arg(long)]
        stream_mute: bool,
    },
}

fn daemon_request(request: l3o_daemon::ipc::Request) -> Result<(), Box<dyn std::error::Error>> {
    use l3o_daemon::ipc::{PROTOCOL_VERSION, RequestFrame, ResponseFrame};
    use l3o_daemon::server;
    let frame = RequestFrame {
        version: PROTOCOL_VERSION,
        seq: 1,
        request,
    };
    let socket = server::socket_path();
    let response: ResponseFrame = server::request(&socket, &frame)?;
    if response.ok {
        if let Some(status) = response.status {
            println!(
                "engine: {}",
                match status.engine {
                    l3o_daemon::ipc::EngineState::Stopped => "stopped",
                    l3o_daemon::ipc::EngineState::Running => "running",
                    l3o_daemon::ipc::EngineState::Failed => "failed",
                }
            );
            if let Some(stats) = status.stats {
                println!(
                    "blocks: {}  callback avg/max: {} / {} ns  source underruns: {}",
                    stats.blocks_rendered,
                    stats.callback_nanos_avg,
                    stats.callback_nanos_max,
                    stats.source_underflows
                );
            }
            if let Some(latency) = status.engine_latency_ms {
                println!("engine latency: {latency:.2} ms (device buffer excluded)");
            }
            if let Some(sources) = status.sources {
                for s in sources {
                    println!(
                        "  bus {:<2} peak {:6.3}  rms {:6.3}  underflows {:>4}  {}{}",
                        s.bus,
                        s.peak,
                        s.rms,
                        s.underflows,
                        if s.stalled { "STALLED " } else { "" },
                        if s.queue_fill > 0 {
                            format!("queue {}", s.queue_fill)
                        } else {
                            String::new()
                        },
                    );
                }
            }
        } else {
            println!("ok");
        }
        Ok(())
    } else {
        let error = response.error.unwrap_or(l3o_daemon::ipc::ErrorReport {
            code: l3o_daemon::ipc::ErrorCode::Internal,
            message: "unknown error".into(),
        });
        Err(format!("{} ({:?})", error.message, error.code).into())
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let filter = if cli.verbose { "debug" } else { "warn" };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter)),
        )
        .init();

    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Option<Command>) -> Result<(), Box<dyn std::error::Error>> {
    match command.unwrap_or(Command::Status) {
        Command::Devices => list_devices(),
        Command::Processes => list_processes(),
        Command::Caps => {
            println!("{}", l3o_io::capabilities_report());
            Ok(())
        }
        Command::Tone { hz, secs, device } => {
            println!("playing {hz} Hz for {secs} s ...");
            l3o_io::play_tone(hz, secs, device.as_deref())?;
            println!("done");
            Ok(())
        }
        Command::Latency { device } => show_latency(device.as_deref()),
        Command::Status => {
            let backend = l3o_platform::detect();
            println!("L3O Audio {}", env!("CARGO_PKG_VERSION"));
            println!("platform backend: {}", backend.name());
            println!("capture library:  flexaudio {}", flexaudio_version());
            println!("playback library: cpal (see Cargo.lock)");
            println!();
            println!("M0 smoke tests: l3o devices | processes | caps | tone | latency");
            Ok(())
        }
        Command::Daemon { command } => match command {
            DaemonCommand::Status => daemon_request(l3o_daemon::ipc::Request::Status),
            DaemonCommand::Start => daemon_request(l3o_daemon::ipc::Request::EngineStart),
            DaemonCommand::Stop => daemon_request(l3o_daemon::ipc::Request::EngineStop),
            DaemonCommand::Shutdown => {
                let result = daemon_request(l3o_daemon::ipc::Request::Shutdown);
                if result.is_ok() {
                    println!("daemon stopped; virtual sinks removed");
                }
                result
            }
            DaemonCommand::SetBus { id, gain_db, mute } => {
                daemon_request(l3o_daemon::ipc::Request::SetBusGain {
                    id,
                    gain_db,
                    muted: mute,
                })
            }
            DaemonCommand::SetSend {
                id,
                mix,
                gain_db,
                off,
            } => daemon_request(l3o_daemon::ipc::Request::SetBusSend {
                id,
                mix: if mix == "monitor" {
                    l3o_core::MixId::Monitor
                } else {
                    l3o_core::MixId::Stream
                },
                send: l3o_core::Send {
                    enabled: !off,
                    gain_db,
                },
            }),
            DaemonCommand::SetMaster {
                monitor_gain_db,
                stream_gain_db,
                monitor_mute,
                stream_mute,
            } => daemon_request(l3o_daemon::ipc::Request::SetMaster {
                master: l3o_core::Master {
                    monitor_gain_db,
                    stream_gain_db,
                    monitor_muted: monitor_mute,
                    stream_muted: stream_mute,
                },
            }),
        },
    }
}

fn list_devices() -> Result<(), Box<dyn std::error::Error>> {
    let outputs = l3o_io::list_output_devices()?;
    println!("Output devices ({}):", outputs.len());
    for device in &outputs {
        let default = if device.is_default { " [default]" } else { "" };
        println!(
            "  {}{} — {} ch, {} Hz, {}, buffer {}..{}",
            device.name,
            default,
            device.channels,
            device.sample_rate,
            device.sample_format,
            device
                .min_buffer_frames
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".to_string()),
            device
                .max_buffer_frames
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".to_string()),
        );
    }

    let captures = l3o_io::list_capture_devices()?;
    println!();
    println!("Capture devices ({}):", captures.len());
    for device in &captures {
        let default = if device.is_default { " [default]" } else { "" };
        println!(
            "  {}{} — {} ({}){}",
            device.name,
            default,
            device.id,
            device.kind,
            if device.format_available {
                format!(", {} ch, {} Hz", device.channels, device.sample_rate)
            } else {
                String::new()
            },
        );
    }
    Ok(())
}

fn list_processes() -> Result<(), Box<dyn std::error::Error>> {
    let processes = l3o_io::list_processes()?;
    println!("Audio processes ({}):", processes.len());
    for process in &processes {
        let state = match process.is_output_active {
            Some(true) => "playing",
            Some(false) => "idle",
            None => "unknown",
        };
        let executable = process.executable.as_deref().unwrap_or("?");
        println!(
            "  {:>6}  {:<28} {:<24} {}",
            process.pid, process.name, executable, state
        );
    }
    Ok(())
}

fn show_latency(device: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let summary = l3o_io::describe_output(device)?;
    println!("device:        {}", summary.name);
    println!("channels:      {}", summary.channels);
    println!("sample rate:   {} Hz", summary.sample_rate);
    println!("sample format: {}", summary.sample_format);
    match (summary.min_buffer_frames, summary.max_buffer_frames) {
        (Some(min), Some(max)) => println!("buffer range:  {min}..{max} frames"),
        _ => println!("buffer range:  unknown"),
    }
    match summary.estimated_latency_ms {
        Some(ms) => println!("min latency:   {ms:.2} ms (device buffer only)"),
        None => println!("min latency:   unknown"),
    }
    Ok(())
}

fn flexaudio_version() -> &'static str {
    // flexaudio does not expose a version constant; keep the pinned version visible.
    "0.8.1"
}
