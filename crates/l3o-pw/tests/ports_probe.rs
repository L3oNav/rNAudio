mod harness;
use harness::HeadlessPipeWire;

#[test]
fn probe_ports() {
    let Some(_pw) = HeadlessPipeWire::start() else {
        eprintln!("SKIP");
        return;
    };
    let session = harness::connect(&_pw);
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
