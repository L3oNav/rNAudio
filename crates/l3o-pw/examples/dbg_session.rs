use l3o_pw::PwSession;

fn main() {
    eprintln!("1 connecting");
    let session = PwSession::connect().expect("connect");
    eprintln!("2 connected");
    let nodes = session.list_nodes().expect("list");
    eprintln!("3 {} nodes", nodes.len());
    let sinks = session.ensure_sinks("dbg").expect("ensure");
    eprintln!("4 {} sinks", sinks.len());
    for s in &sinks {
        eprintln!("   {:?} id={}", s.state, s.node_id);
    }
}
