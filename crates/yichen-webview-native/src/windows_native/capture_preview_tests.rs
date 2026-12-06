use super::open_capture_stream;
use std::path::PathBuf;

struct OwnedFixture(PathBuf);

impl OwnedFixture {
    fn new() -> Self {
        let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.validation");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = parent.join(format!("capture-create-new-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&path).expect("new owned fixture");
        Self(path)
    }
}

impl Drop for OwnedFixture {
    fn drop(&mut self) {
        // Only the three finite names created by these tests are removed.
        for name in ["capture.png", "sentinel.png", "alias.png"] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[test]
fn new_capture_stream_refuses_same_name_without_touching_bytes() {
    let fixture = OwnedFixture::new();
    let path = fixture.0.join("capture.png");
    drop(open_capture_stream(&path, false).expect("new file"));
    std::fs::write(&path, b"existing capture").expect("owned sentinel");
    assert!(open_capture_stream(&path, false).is_err());
    assert_eq!(std::fs::read(&path).expect("preserved file"), b"existing capture");
}

#[test]
fn new_capture_stream_refuses_hard_link_without_touching_original() {
    let fixture = OwnedFixture::new();
    let original = fixture.0.join("sentinel.png");
    let alias = fixture.0.join("alias.png");
    std::fs::write(&original, b"original bytes").expect("owned sentinel");
    std::fs::hard_link(&original, &alias).expect("owned hard link");
    assert!(open_capture_stream(&alias, false).is_err());
    assert_eq!(std::fs::read(&original).expect("original"), b"original bytes");
    assert_eq!(std::fs::read(&alias).expect("alias"), b"original bytes");
}

#[test]
fn existing_capture_entry_keeps_replace_owned_pending_semantics() {
    let fixture = OwnedFixture::new();
    let path = fixture.0.join("capture.png");
    std::fs::write(&path, b"owned pending").expect("pending file");
    drop(open_capture_stream(&path, true).expect("original replacement mode"));
    assert!(std::fs::read(&path).expect("recreated pending").is_empty());
}
