//! Owned diagnostic witness for native-dialog target continuity. This calls
//! the real shared transaction; its move is only the existing fixture primitive.
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use yichen_files::local_save::{LocalSaveOutcome, LocalSaveTarget, save_bytes};

fn fixture_move_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    fs::hard_link(source, target)?;
    fs::remove_file(source)
}

fn fixture() -> PathBuf {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = workspace.join(".validation").join(format!(
        "local-save-target-binding-{}-{suffix}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    root
}

#[test]
#[ignore = "diagnostic parent-entity substitution witness; run only in T4's consolidated slot"]
fn current_path_target_can_save_into_a_different_same_named_parent() {
    let root = fixture();
    let selected_parent = root.join("selected-parent");
    let retained_parent = root.join("retained-original-parent");
    fs::create_dir(&selected_parent).unwrap();
    fs::write(
        selected_parent.join("result.bin"),
        b"selected original bytes",
    )
    .unwrap();
    let target =
        LocalSaveTarget::from_native_dialog(selected_parent.join("result.bin"), "bin").unwrap();

    // Both endpoints are known fixture children. No user's directory is moved.
    assert!(selected_parent.canonicalize().unwrap().starts_with(&root));
    assert_eq!(retained_parent.parent(), Some(root.as_path()));
    fs::rename(&selected_parent, &retained_parent).unwrap();
    fs::create_dir(&selected_parent).unwrap();
    fs::write(
        selected_parent.join("result.bin"),
        b"unrelated replacement bytes",
    )
    .unwrap();

    let outcome = save_bytes(&target, b"new save bytes", fixture_move_no_replace);
    assert_eq!(
        outcome,
        LocalSaveOutcome::Saved {
            retained_recovery_copy: false
        }
    );
    assert_eq!(
        fs::read(retained_parent.join("result.bin")).unwrap(),
        b"selected original bytes"
    );
    assert_eq!(
        fs::read(selected_parent.join("result.bin")).unwrap(),
        b"new save bytes"
    );
    eprintln!(
        "actual shared transaction parent-substitution witness retained at {}",
        root.display()
    );
}
