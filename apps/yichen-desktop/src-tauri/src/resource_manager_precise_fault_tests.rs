use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use super::*;
use crate::resource_stage2_direct_runtime::shutdown_fault_fixture::{
    poison_shutdown_gate, restore_shutdown_gate,
};

// shutdown has no store work when routes and execution claims are empty. This
// closed, handshake-only client satisfies that otherwise unrelated dependency.
fn unused_store_with_closed_handshake_client() -> Arc<PostgresResourceIdentityStore> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .expect("owned loopback handshake listener");
    let address = listener.local_addr().expect("owned listener address");
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("single fixture connection");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("bounded startup read");
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("bounded startup reply");
        let mut length = [0_u8; 4];
        stream.read_exact(&mut length).expect("startup length");
        let length = usize::try_from(u32::from_be_bytes(length)).expect("startup length fits");
        assert!((8..=1024).contains(&length), "bounded startup packet only");
        let mut startup = vec![0_u8; length - 4];
        stream.read_exact(&mut startup).expect("startup body");
        assert_eq!(
            &startup[..4],
            &196_608_u32.to_be_bytes(),
            "protocol v3 startup"
        );
        stream
            .write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
            .expect("authentication-ok and ready only");
        // The socket and listener close here, before the runtime under test is
        // constructed. There is no SQL implementation or PostgreSQL process.
        length
    });
    let client = postgres::Config::new()
        .host("127.0.0.1")
        .port(address.port())
        .user("r14-unused-client")
        .dbname("r14-unused-client")
        .ssl_mode(postgres::config::SslMode::Disable)
        .connect_timeout(Duration::from_secs(2))
        .connect(postgres::NoTls)
        .expect("handshake-only client");
    let startup_bytes = worker.join().expect("handshake fixture completed");
    println!(
        "R14 unused-client fixture: connections=1 startup_bytes={startup_bytes} reply_bytes=15 sql_frames=0 postgres_processes=0"
    );
    Arc::new(PostgresResourceIdentityStore::new(client))
}

#[test]
fn clear_retains_failed_stage2_runtime_arc_until_real_shutdown_retry_succeeds() {
    let parent = std::env::temp_dir()
        .canonicalize()
        .expect("owned fixture parent");
    let root = parent.join(format!(
        "yichen-r14-stage2-map-{}",
        random_hex(8).expect("owned fixture suffix")
    ));
    let layout = yichen_runtime::DataRootLayout::initialize(
        &std::env::current_exe().expect("test executable"),
        Some(&root),
    )
    .expect("new isolated fixture layout");
    let root = root.canonicalize().expect("owned fixture absolute root");
    assert_eq!(root.parent(), Some(parent.as_path()));
    println!("R14 Stage2 map synthetic fixture: {}", root.display());
    let manager = DesktopResourceManagerState::new(
        Arc::new(ControlledFileRegistry::default()),
        root.join("managed"),
    );
    let workbench = DesktopLlmWorkbenchState::new(layout);
    let store = unused_store_with_closed_handshake_client();
    let failed = Arc::new(ResourceStage2DirectRuntime::new(
        Arc::clone(&store),
        workbench.runtime_bridge(),
        "r14-failed".to_owned(),
    ));
    let other = Arc::new(ResourceStage2DirectRuntime::new(
        store,
        workbench.runtime_bridge(),
        "r14-other".to_owned(),
    ));
    let failed_key = ("owner".to_owned(), "a-failed-old-epoch".to_owned());
    let other_key = ("owner".to_owned(), "z-other-old-epoch".to_owned());
    {
        let mut runtimes = manager.stage2_direct_runtimes.lock().expect("runtime map");
        runtimes.insert(failed_key.clone(), Arc::clone(&failed));
        runtimes.insert(other_key.clone(), Arc::clone(&other));
    }
    let initial_epoch = manager.runtime_session_epoch.load(Ordering::Acquire);
    poison_shutdown_gate(&failed);

    assert_eq!(
        manager.clear(),
        Err("resource.stage2.runtime_gate_unavailable")
    );
    assert!(
        !failed.is_healthy(),
        "the real failed shutdown set its fence"
    );
    assert!(
        !other.is_healthy(),
        "failure cannot skip later runtime shutdown"
    );
    {
        let runtimes = manager
            .stage2_direct_runtimes
            .lock()
            .expect("retained runtime map");
        assert_eq!(runtimes.len(), 1);
        assert!(Arc::ptr_eq(
            runtimes.get(&failed_key).expect("failed runtime retained"),
            &failed
        ));
        assert!(
            !runtimes.contains_key(&other_key),
            "successful runtime alone is removed"
        );
    }
    assert_eq!(
        manager.runtime_session_epoch.load(Ordering::Acquire),
        initial_epoch + 1
    );

    restore_shutdown_gate(&failed);
    assert_eq!(
        manager.clear(),
        Ok(()),
        "retry must invoke the retained concrete runtime"
    );
    assert!(
        manager
            .stage2_direct_runtimes
            .lock()
            .expect("runtime map after retry")
            .is_empty()
    );
    assert_eq!(
        manager.runtime_session_epoch.load(Ordering::Acquire),
        initial_epoch + 2
    );
    println!(
        "R14 outer manager.clear: calls=2 runtime_shutdown_calls=3 injected_failures=1 successful_removals=2 explicit_retries=1"
    );

    drop(manager);
    drop(workbench);
    drop(failed);
    drop(other);
    fs::remove_dir_all(&root).expect("remove only owned synthetic fixture root");
}
