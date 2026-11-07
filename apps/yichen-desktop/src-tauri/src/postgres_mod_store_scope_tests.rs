use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, mpsc};

use super::*;

static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn data_root() -> (DataRootLayout, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "yichen-mod-store-scope-{}-{}",
        std::process::id(),
        FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(root.join("program")).expect("isolated program directory");
    let executable = root.join("program/yichen-test.exe");
    fs::write(&executable, b"isolated ModStore accessor test").expect("fixture executable");
    let layout = DataRootLayout::initialize(&executable, Some(&root.join("data")))
        .expect("isolated data root");
    (layout, root)
}

#[test]
fn mod_store_scoped_accessor_never_activates_or_substitutes_a_workspace() {
    let (layout, root) = data_root();
    let state = DesktopPostgresState::new(layout);
    let original = "a".repeat(32);
    assert_eq!(
        state.mod_store_for_workspace(&original).err(),
        Some("mod_store.not_initialized")
    );
    *state.active_workspace_key.lock().unwrap() = Some(original.clone());
    assert_eq!(
        state.mod_store_for_workspace(&original).err(),
        Some("mod_store.not_initialized")
    );
    *state.active_workspace_key.lock().unwrap() = Some("b".repeat(32));
    assert_eq!(
        state.mod_store_for_workspace(&original).err(),
        Some("remote.request_context_changed")
    );
    assert!(state.manager.lock().unwrap().is_none());
    assert!(state.mod_store.lock().unwrap().is_none());
    drop(state);
    fs::remove_dir_all(root).expect("remove only isolated accessor fixture");
}

#[test]
fn mod_store_scoped_accessor_waits_for_the_original_workspace_activation() {
    let (layout, root) = data_root();
    let state = DesktopPostgresState::new(layout);
    let original = "a".repeat(32);
    for terminal in [None, Some("b".repeat(32))] {
        let activation = state.workspace_activation.lock().unwrap();
        *state.active_workspace_key.lock().unwrap() = Some(original.clone());
        let barrier = Barrier::new(2);
        let (sender, receiver) = mpsc::channel();
        std::thread::scope(|threads| {
            let reader = threads.spawn(|| {
                barrier.wait();
                sender
                    .send(state.mod_store_for_workspace(&original).err())
                    .expect("accessor result");
            });
            barrier.wait();
            assert!(matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)));
            *state.active_workspace_key.lock().unwrap() = terminal.clone();
            drop(activation);
            assert_eq!(
                receiver.recv().expect("terminal accessor result"),
                Some(if terminal.is_some() {
                    "remote.request_context_changed"
                } else {
                    "mod_store.not_initialized"
                })
            );
            reader.join().expect("accessor reader");
        });
    }
    assert!(state.manager.lock().unwrap().is_none());
    drop(state);
    fs::remove_dir_all(root).expect("remove only isolated activation fixture");
}

#[test]
fn mod_store_scoped_accessor_fails_closed_on_activation_poison() {
    let (layout, root) = data_root();
    let state = DesktopPostgresState::new(layout);
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _activation = state.workspace_activation.lock().unwrap();
        panic!("synthetic ModStore activation poison");
    }));
    assert!(poisoned.is_err());
    assert_eq!(
        state.mod_store_for_workspace(&"a".repeat(32)).err(),
        Some("mod_store.component_runtime_unavailable")
    );
    assert!(state.manager.lock().unwrap().is_none());
    drop(state);
    fs::remove_dir_all(root).expect("remove only isolated poisoned fixture");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime; not an App acceptance"]
fn mod_store_scoped_accessor_preserves_exact_original_arcs_across_reactivation() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("explicit PostgreSQL runtime"),
    )
    .canonicalize()
    .expect("canonical PostgreSQL runtime");
    let (layout, root) = data_root();
    let state = DesktopPostgresState::new_with_runtime_root(layout, runtime);
    let original_key = "a".repeat(32);
    state.activate_workspace(&original_key).unwrap();
    let original = state.mod_store_for_workspace(&original_key).unwrap();
    assert!(Arc::ptr_eq(&original, &state.mod_store().unwrap()));

    state.activate_workspace(&original_key).unwrap();
    let replacement = state.mod_store_for_workspace(&original_key).unwrap();
    assert!(!Arc::ptr_eq(&original, &replacement));
    let activation = state.workspace_activation.lock().unwrap();
    *state.active_workspace_key.lock().unwrap() = None;
    *state.mod_store.lock().unwrap() = Some(Arc::clone(&original));
    let barrier = Barrier::new(2);
    let (sender, receiver) = mpsc::channel();
    std::thread::scope(|threads| {
        let reader = threads.spawn(|| {
            barrier.wait();
            sender
                .send(state.mod_store_for_workspace(&original_key).unwrap())
                .expect("captured original store");
        });
        barrier.wait();
        *state.mod_store.lock().unwrap() = Some(Arc::clone(&replacement));
        *state.active_workspace_key.lock().unwrap() = Some(original_key.clone());
        drop(activation);
        assert!(Arc::ptr_eq(&receiver.recv().unwrap(), &replacement));
        reader.join().expect("original-store reader");
    });

    state.activate_workspace(&"b".repeat(32)).unwrap();
    assert_eq!(
        state.mod_store_for_workspace(&original_key).err(),
        Some("remote.request_context_changed")
    );
    drop(original);
    drop(replacement);
    state.shutdown();
    drop(state);
    fs::remove_dir_all(root).expect("remove only isolated PostgreSQL fixture");
}
