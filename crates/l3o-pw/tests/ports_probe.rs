mod harness;
use harness::HeadlessPipeWire;
use l3o_pw::PwSession;

#[test]
fn probe_ports() {
    let Some(_pw) = HeadlessPipeWire::start() else {
        eprintln!("SKIP");
        return;
    };
    let session = PwSession::connect().expect("connect");
    session.ensure_sinks("probe").expect("ensure");
    let ports = session.list_ports().expect("ports");
    eprintln!("=== {} ports ===", ports.len());
    for p in &ports {
        eprintln!(
            "node={} dir={} name={} monitor={:?} props: {}",
            p.node_id, p.direction, p.name, p.monitor, p.raw
        );
    }
    let nodes = session.list_nodes().expect("nodes");
    eprintln!("=== nodes ===");
    for n in &nodes {
        eprintln!("{:?}", n);
    }
}
