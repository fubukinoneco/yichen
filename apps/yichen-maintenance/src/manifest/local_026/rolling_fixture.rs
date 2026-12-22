//! Test-only publisher pins for the same 0.2.6 admission algorithm, never for an actual artifact.
use super::*;
use crate::manifest::classify_verified_setup_transition;
use std::{cell::Cell, fs, path::Path};

std::thread_local! { static POLICY: Cell<Option<&'static Policy>> = const { Cell::new(None) }; }

pub(super) fn test_policy() -> Option<&'static Policy> { POLICY.get() }

struct Scope;
impl Drop for Scope {
    fn drop(&mut self) { POLICY.set(None); }
}

pub(crate) fn with_rolling_setup_review<T>(root: &Path, predecessors: [&PortableRelease; 2],
    run: impl FnOnce(&PortableRelease) -> T) -> T {
    assert!(test_policy().is_none(), "fixture trust must not nest");
    assert_eq!(predecessors.map(|p| p.version.as_str()), ["0.2.4", "0.2.5"]);
    assert!(predecessors.iter().all(|p| !Policy::bundled().unwrap().source(p)));
    let original = PortableRelease::read(root).unwrap();
    let revision = "source-export:synthetic-026-rolling";
    let source_support_sha256 = support_digest(predecessors[0].maintenance.as_ref().unwrap()).unwrap();
    assert_eq!(support_digest(predecessors[1].maintenance.as_ref().unwrap()).as_ref(), Some(&source_support_sha256));
    let policy = Policy { schema_version: 1, target_version: TARGET.into(),
        source_support_sha256, target_support_sha256: support_digest(original.maintenance.as_ref().unwrap()),
        predecessors: predecessors.map(|release| Source { version: release.version.clone(),
            build_id: release.build_id.clone().unwrap(), manifest_sha256: release.manifest_sha256().unwrap().into() }) };
    for source in &policy.predecessors {
        let path = root.join("docs/maintenance/forward").join(&source.build_id);
        fs::create_dir_all(&path).unwrap();
        let evidence = serde_json::to_vec(&serde_json::json!({"fixture_only":true,
            "source_version":source.version,"source_manifest_sha256":source.manifest_sha256})).unwrap();
        let digest = format!("{:x}", Sha256::digest(&evidence));
        fs::write(path.join("evidence.json"), evidence).unwrap();
        fs::write(path.join("review.json"), policy.proof(source, revision, &digest).unwrap()).unwrap();
    }
    let ids = policy.predecessors.iter().map(|p| p.build_id.clone()).collect();
    PortableRelease::seal_with_startup_protocol(root, "synthetic 026 setup".into(), Some(revision.into()),
        ids, SHORT_STARTUP_PROTOCOL).unwrap();
    let release = PortableRelease::read(root).unwrap();
    for previous in predecessors {
        assert_eq!(classify_verified_setup_transition(&release, previous).unwrap_err(), DENIED);
        assert_eq!(release.classify_program_only_transition(previous).unwrap_err(), REQUIRED);
    }
    // The production policy API returns a static reference. The small, test-only
    // policy allocation outlives that reference without ever binding other threads.
    POLICY.set(Some(Box::leak(Box::new(policy))));
    let _scope = Scope;
    for previous in predecessors {
        assert_eq!(classify_verified_setup_transition(&release, previous).unwrap(), ProgramOnlyTransition::ReviewedLocal026);
    }
    run(&release)
}
