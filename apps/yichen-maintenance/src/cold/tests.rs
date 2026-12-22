use super::*;

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::manifest::fast_program::{BROWSER_RUNTIME_MEMBERS, STARTUP_MEMBERS};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("owned fixture boundary");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = boundary.join(format!(".cold-stop-{}-{stamp}-{sequence:x}", std::process::id()));
        fs::create_dir(&root).expect("exclusive fixture");
        Self(root)
    }

    fn program(&self) -> (PathBuf, PathBuf, PathBuf) {
        let installation = self.0.join("installation");
        let current = installation.join(".r/1234567890abcdef");
        let data = installation.join("data");
        fs::create_dir_all(&data).expect("data");
        write(&installation.join("yichen.exe"), b"inert launcher");
        for name in STARTUP_MEMBERS.into_iter().chain(BROWSER_RUNTIME_MEMBERS) {
            write(&current.join(name), b"inert startup fixture");
        }
        (installation, current, data)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("owned boundary");
        assert!(self.0.starts_with(&boundary));
        fs::remove_dir_all(&self.0).expect("only owned fixture cleanup");
    }
}

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("fixture directory");
    fs::write(path, data).expect("fixture bytes");
}

#[test]
fn internal_modern_v2_cold_stop_only_probes_bound_startup_files() {
    let fixture = Fixture::new();
    let (installation, current, data) = fixture.program();
    let outside = [
        installation.join(".r/9999999999999999/runtime/unused.dll"),
        installation.join("releases/legacy/runtime/unused.exe"),
        installation.join("runtime/historical/unused.dll"),
        current.join("runtime/unrelated-package/model.weights"),
        data.join("unknown-owner/opaque.bin"),
    ];
    let held: Vec<_> = outside.iter().map(|path| {
        write(path, b"do not open during shutdown proof");
        OpenOptions::new().read(true).share_mode(0).open(path).expect("live but outside startup probe")
    }).collect();
    let (lease, trace) = release::observation::observe(|| {
        ColdLease::wait_for_program_update(&installation, &current, &data, Duration::ZERO)
    });
    let lease = lease.expect("bounded shutdown proof, not a tree walk");
    assert!(trace.iter().all(|(_, _, op)| !matches!(*op, "read_directory" | "next_entry")));
    let opened = trace.iter().filter(|(_, _, op)| *op == "open_file").map(|(scope, path, _)| {
        assert_eq!(*scope, "program");
        path.components().map(|part| part.as_os_str().to_str().unwrap()).collect::<Vec<_>>().join("/")
    }).collect::<Vec<_>>();
    let expected = std::iter::once("yichen.exe".to_owned())
        .chain(STARTUP_MEMBERS.into_iter().chain(BROWSER_RUNTIME_MEMBERS)
            .map(|name| format!(".r/1234567890abcdef/{name}"))).collect::<Vec<_>>();
    assert_eq!(opened, expected);
    assert!(DataWriterLease::acquire(&data).is_err(), "writer fence retained");
    drop((held, lease));
}

#[test]
fn internal_modern_cold_stop_refuses_shared_launcher_and_sidecar_handles_with_diagnostics() {
    let fixture = Fixture::new();
    let (installation, current, data) = fixture.program();
    for path in [installation.join("yichen.exe"), current.join("runtime/beichen-sidecar/beichen-sidecar.exe")] {
        let held = OpenOptions::new().read(true).share_mode(7).open(&path).expect("live shared reader");
        assert_eq!(ColdLease::wait_for_program_update(&installation, &current, &data, Duration::ZERO).err().as_deref(),
            Some("maintenance.cold_stop_not_proved"));
        let release::Failure::Busy(error) = release::startup_files(&installation, &current, None).unwrap_err()
            else { panic!("live startup image must block proof"); };
        assert!(error.starts_with("maintenance.file_in_use:scope=program:relative_path="), "{error}");
        assert!(error.contains(path.file_name().unwrap().to_str().unwrap()), "{error}");
        assert!(error.ends_with(":operation=open_file:os_error=32"), "{error}");
        drop(held);
    }
    assert!(ColdLease::wait_for_program_update(&installation, &current, &data, Duration::ZERO).is_ok());
}

#[test]
fn internal_browser_module_v2_cold_stop_requires_old_fixed_runtime_release_without_profile_access() {
    let fixture = Fixture::new();
    let (installation, current, data) = fixture.program();
    let profile = data.join("identities").join("a".repeat(64)).join("browser-profile/EBWebView/Default/Network/Cookies");
    write(&profile, b"retained browser credentials");
    let credential_lock = OpenOptions::new().read(true).share_mode(0).open(&profile).unwrap();
    for member in BROWSER_RUNTIME_MEMBERS {
        let held = OpenOptions::new().read(true).share_mode(7).open(current.join(member)).unwrap();
        assert_eq!(ColdLease::wait_for_program_update(&installation, &current, &data, Duration::ZERO)
            .err().as_deref(), Some("maintenance.cold_stop_not_proved"), "old browser image still in use: {member}");
        drop(held);
    }
    let (lease, trace) = release::observation::observe(||
        ColdLease::wait_for_program_update(&installation, &current, &data, Duration::ZERO));
    let lease = lease.expect("released program, retained unreadable credentials");
    assert!(!trace.iter().any(|(scope, path, _)| *scope == "data" && path.starts_with("identities")));
    drop((lease, credential_lock));
    assert_eq!(fs::read(profile).unwrap(), b"retained browser credentials");
}

#[test]
fn legacy_cold_walk_fails_with_scope_when_the_deadline_has_expired() {
    let fixture = Fixture::new();
    let (_, _, data) = fixture.program();
    let (proof, trace) = release::observation::observe(|| release::walk_data(&data, BackupDataScope::Full, Some(Instant::now())));
    let release::Failure::Fatal(error) = proof.unwrap_err() else { panic!("expired proof is terminal"); };
    assert_eq!(error, "maintenance.cold_stop_scan_timeout:scope=data:relative_path=\".\":operation=metadata:os_error=none");
    assert!(trace.is_empty(), "deadline is enforced before filesystem work");
}

#[test]
fn internal_modern_v2_backup_only_excludes_bound_webview_members_and_checks_opaque_data() {
    let fixture = Fixture::new();
    let source = fixture.0.join("source");
    let target = fixture.0.join("target");
    let private = tree::create_private_copy_target(&target).expect("empty private target");
    let default = format!("identities/{}/browser-profile/EBWebView/Default", "a".repeat(64));
    let sct = "SCT Auditing Pending Reports01234567-89ab-cdef-0123-456789abcdef.tmp";
    let ts = "TransportSecurity01234567-89ab-cdef-0123-456789abcdef.tmp";
    let omitted = [format!("{default}/Cache/Cache_Data/f_0001"), format!("{default}/Shared Dictionary/cache/entry"),
        format!("{default}/Network/{sct}"), format!("{default}/Network/{ts}")];
    let kept = [format!("{default}/Network/Cookies"), format!("{default}/Network/TransportSecurity"),
        format!("{default}/Network/unknown.tmp"), format!("{default}/History"),
        format!("identities/{}/browser-profile/EBWebView/Profile 1/Network/{ts}", "a".repeat(64)),
        "unknown-owner/owner.sqlite".into()];
    for name in omitted.iter().chain(&kept) { write(&source.join(name), name.as_bytes()); }
    let retained: Vec<_> = omitted.iter().skip(2).map(|name|
        OpenOptions::new().read(true).share_mode(0).open(source.join(name)).expect("retained file may not be opened")).collect();
    let owner = OpenOptions::new().read(true).share_mode(7).open(source.join(&kept[5])).expect("opaque live reader");
    let scope = BackupDataScope::IdentityWebviewLocalExceptionsV1;
    let blocked = tree::copy_scoped_cold_data(&source, &target, &private, scope).expect_err("included live reader must block copy");
    assert!(blocked.starts_with("maintenance.file_in_use:scope=data:relative_path=") && blocked.contains("owner.sqlite"), "{blocked}");
    assert!(fs::read_dir(&target).unwrap().next().is_none(), "no partial copy on source admission failure");
    drop(owner);
    tree::copy_scoped_cold_data(&source, &target, &private, scope).expect("exact DAT/ACL snapshot under the new scope");
    drop(retained);
    for name in &omitted {
        assert!(!target.join(name).exists(), "unexpected retained path in backup: {name}");
        assert_eq!(fs::read(source.join(name)).unwrap(), name.as_bytes(), "original must stay in place: {name}");
    }
    for name in &kept { assert_eq!(fs::read(target.join(name)).unwrap(), name.as_bytes(), "required data: {name}"); }
}

#[test]
fn internal_browser_module_v2_cold_and_copy_skip_only_exact_retired_entries_and_new_udf() {
    let fixture = Fixture::new();
    let source = fixture.0.join("source");
    let target = fixture.0.join("target");
    let private = tree::create_private_copy_target(&target).unwrap();
    let person = PathBuf::from("identities").join("a".repeat(64));
    let locked = ["browser-profile", "browser-service/operations-v2/opaque", ".browser-profile-retired-v1/still-busy",
        "browser-module-v2/profile/EBWebView/opaque"];
    let held = locked.map(|name| {
        let path = source.join(&person).join(name);
        write(&path, b"never open retained material");
        OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
    });
    let protected = person.join("browser-module-v2/browser-service/site-ai-policy.json");
    write(&source.join(&protected), b"keep the new service owner data");
    let scope = BackupDataScope::IdentityBrowserModuleV2RetainedV1;
    let (result, trace) = release::observation::observe(|| release::walk_data(&source, scope, None));
    result.unwrap();
    for member in locked { assert!(!trace.iter().any(|(_, path, _)| path.starts_with(person.join(member)))); }
    let active_lock = OpenOptions::new().read(true).share_mode(0).open(source.join(&protected)).unwrap();
    assert!(tree::copy_scoped_cold_data(&source, &target, &private, scope).unwrap_err().contains("site-ai-policy.json"));
    drop(active_lock);
    tree::copy_scoped_cold_data(&source, &target, &private, scope).unwrap();
    drop(held);
    for member in locked {
        assert!(!target.join(&person).join(member).exists());
        assert_eq!(fs::read(source.join(&person).join(member)).unwrap(), b"never open retained material");
    }
    assert_eq!(fs::read(target.join(protected)).unwrap(), b"keep the new service owner data");
    assert!(tree::live_data_shape(&source, BackupDataScope::IdentityWebviewProfileRetainedV1)
        .unwrap_err().contains("maintenance.directory_expected"), "historical special scope still rejects a file at the old UDF root");
}
