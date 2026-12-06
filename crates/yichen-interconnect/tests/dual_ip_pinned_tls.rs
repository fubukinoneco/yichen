use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use yichen_interconnect::{
    PinnedServerCertificate, RemoteTlsClient, RemoteTlsListener, RemoteTransportTimeouts,
    build_server_config, generate_tls_identity,
};

const REQUESTS_PER_DIRECTION: u64 = 10;

#[test]
fn distinct_loopback_ips_serve_independent_pinned_tls_peers() {
    let peer_a_id = "11111111111111111111111111111111";
    let peer_b_id = "22222222222222222222222222222222";
    let peer_a_ip = Ipv4Addr::new(127, 0, 0, 2);
    let peer_b_ip = Ipv4Addr::new(127, 0, 0, 3);

    let peer_a_tls = generate_tls_identity(peer_a_id).expect("peer A TLS identity");
    let peer_b_tls = generate_tls_identity(peer_b_id).expect("peer B TLS identity");
    assert_ne!(peer_a_tls.fingerprint(), peer_b_tls.fingerprint());

    let peer_a_pin = PinnedServerCertificate::new(
        peer_a_id,
        peer_a_tls.certificate_der().to_vec(),
        peer_a_tls.fingerprint().clone(),
    )
    .expect("peer A pin");
    let peer_b_pin = PinnedServerCertificate::new(
        peer_b_id,
        peer_b_tls.certificate_der().to_vec(),
        peer_b_tls.fingerprint().clone(),
    )
    .expect("peer B pin");

    let peer_a_listener = RemoteTlsListener::bind(
        SocketAddr::new(IpAddr::V4(peer_a_ip), 0),
        build_server_config(
            peer_a_tls.certificate_der(),
            peer_a_tls.private_key_pkcs8_der(),
        )
        .expect("peer A server config"),
        RemoteTransportTimeouts::default(),
    )
    .expect("bind peer A listener");
    let peer_b_listener = RemoteTlsListener::bind(
        SocketAddr::new(IpAddr::V4(peer_b_ip), 0),
        build_server_config(
            peer_b_tls.certificate_der(),
            peer_b_tls.private_key_pkcs8_der(),
        )
        .expect("peer B server config"),
        RemoteTransportTimeouts::default(),
    )
    .expect("bind peer B listener");
    let peer_a_address = peer_a_listener.local_addr().expect("peer A address");
    let peer_b_address = peer_b_listener.local_addr().expect("peer B address");
    assert_eq!(peer_a_address.ip(), IpAddr::V4(peer_a_ip));
    assert_eq!(peer_b_address.ip(), IpAddr::V4(peer_b_ip));
    assert_ne!(peer_a_address, peer_b_address);

    let peer_a_server = serve(peer_a_listener, "peer-a");
    let peer_b_server = serve(peer_b_listener, "peer-b");

    let a_to_b = exercise(
        "peer-a",
        "peer-b",
        peer_b_address,
        &peer_b_pin,
        REQUESTS_PER_DIRECTION,
    );
    let b_to_a = exercise(
        "peer-b",
        "peer-a",
        peer_a_address,
        &peer_a_pin,
        REQUESTS_PER_DIRECTION,
    );

    peer_a_server.join().expect("peer A server thread");
    peer_b_server.join().expect("peer B server thread");

    println!(
        "dual_ip_tls peer_a={peer_a_address} peer_b={peer_b_address} repetitions={} a_to_b_ms={a_to_b:?} b_to_a_ms={b_to_a:?}",
        REQUESTS_PER_DIRECTION
    );
}

fn serve(listener: RemoteTlsListener, service: &'static str) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for expected_sequence in 0..REQUESTS_PER_DIRECTION {
            let mut connection = loop {
                match listener.accept() {
                    Ok(Some(connection)) => break connection,
                    Ok(None) => thread::sleep(Duration::from_millis(2)),
                    Err(error) => panic!("{service} accept: {error:?}"),
                }
            };
            let request: Value = connection.receive().expect("receive request");
            assert_eq!(request["target"], service);
            assert_eq!(request["sequence"], expected_sequence);
            connection
                .send(&json!({"service": service, "sequence": expected_sequence}))
                .expect("send response");
        }
    })
}

fn exercise(
    source: &str,
    target: &str,
    target_address: SocketAddr,
    pin: &PinnedServerCertificate,
    repetitions: u64,
) -> Vec<u128> {
    let client =
        RemoteTlsClient::new(pin, RemoteTransportTimeouts::default()).expect("pinned TLS client");
    let mut elapsed_ms = Vec::with_capacity(repetitions as usize);
    for sequence in 0..repetitions {
        let started_at = Instant::now();
        let mut connection = client
            .connect_candidates(&[format!("https://{target_address}")])
            .expect("connect to pinned peer");
        connection
            .send(&json!({"source": source, "target": target, "sequence": sequence}))
            .expect("send request");
        let response: Value = connection.receive().expect("receive response");
        assert_eq!(response, json!({"service": target, "sequence": sequence}));
        elapsed_ms.push(started_at.elapsed().as_millis());
    }
    elapsed_ms
}
