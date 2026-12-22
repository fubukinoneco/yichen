use super::*;
use std::path::PathBuf;

pub(crate) const CACHE_PATHS: [&str; 2] = ["Cache/Cache_Data", "Shared Dictionary/cache"];
const NO_VARY_SEARCH_PATH: &str = "Cache/No_Vary_Search";
pub(crate) const SHARED_DICTIONARY_DB_FILES: [&str; 4] = [
    "Shared Dictionary/db", "Shared Dictionary/db-journal", "Shared Dictionary/db-shm", "Shared Dictionary/db-wal",
];
pub(crate) const NETWORK_TEMPS: [&str; 2] = [
    "Network/SCT Auditing Pending Reports01234567-89AB-CDEF-0123-456789ABCDEF.tmp",
    "Network/TransportSecurity89abcdef-0123-4567-89ab-cdef01234567.tmp",
];

pub(crate) fn profile_root(data: &Path) -> PathBuf {
    data.join("identities").join("a".repeat(64)).join("browser-profile/EBWebView/Default")
}

#[test]
fn identity_webview_scope_matches_exact_type_and_layout() {
    for scope in [BackupDataScope::IdentityWebviewLocalExceptionsV1, BackupDataScope::IdentityWebviewLocalExceptionsV2,
        BackupDataScope::IdentityWebviewLocalExceptionsV3] {
        assert_existing_exceptions(scope);
    }
}

fn assert_existing_exceptions(scope: BackupDataScope) {
    let profile = profile_root(Path::new(""));
    for leaf in CACHE_PATHS {
        let path = profile.join(leaf);
        assert!(scope.excludes_directory(&path));
        assert!(!scope.excludes_file(&path));
        assert!(!BackupDataScope::Full.excludes_directory(&path));
        assert!(!scope.excludes_directory(&path.join("member.bin")));
        assert!(!scope.excludes_directory(&profile.with_file_name("Profile 1").join(leaf)));
        assert!(!scope.excludes_directory(&Path::new("non-data").join(path)));
    }
    for leaf in NETWORK_TEMPS {
        let path = profile.join(leaf);
        assert!(scope.excludes_file(&path));
        assert!(!scope.excludes_directory(&path));
        assert!(!BackupDataScope::Full.excludes_file(&path));
    }
    for leaf in ["Cache", "Cache/cache_data", "Shared Dictionary", "Service Worker/CacheStorage", "Network",
        "Network/Cookies", "Network/Cookies.tmp", "Network/TransportSecurity", "Network/SCT Auditing Pending Reports",
        "Network/TransportSecurity12345678-1234-1234-1234-12345678901z.tmp",
        "Network/TransportSecurity{12345678-1234-1234-1234-123456789012}.tmp",
        "Network/TransportSecurity12345678123412341234123456789012.tmp",
        "Network/TransportSecurity12345678-1234-1234-1234-123456789012.tmp.bak",
        "Network/Other12345678-1234-1234-1234-123456789012.tmp", "Default/Network/Cookies", "History", "Login Data"] {
        assert!(!scope.excludes_directory(&profile.join(leaf)), "{leaf}");
        assert!(!scope.excludes_file(&profile.join(leaf)), "{leaf}");
    }
    for person in ["a".repeat(63), "A".repeat(64), "g".repeat(64)] {
        let other = Path::new("identities").join(person).join("browser-profile/EBWebView/Default");
        assert!(!scope.excludes_directory(&other.join(CACHE_PATHS[0])));
        assert!(!scope.excludes_file(&other.join(NETWORK_TEMPS[0])));
    }
}

#[test]
fn internal_identity_webview_v2_adds_only_the_exact_no_vary_search_directory() {
    let scope = BackupDataScope::IdentityWebviewLocalExceptionsV2;
    let profile = profile_root(Path::new(""));
    let exact = profile.join(NO_VARY_SEARCH_PATH);
    for older in [BackupDataScope::Full, BackupDataScope::IdentityWebviewLocalExceptionsV1] {
        assert!(!older.excludes_directory(&exact));
    }
    assert!(scope.excludes_directory(&exact));
    assert!(!scope.excludes_file(&exact));
    for other in [exact.join("entry.bin"), profile.join("No_Vary_Search"), profile.join("Cache/no_vary_search"),
        profile.join("Cache/No_Vary_Search_old"), profile.join("Cache/No_Vary_Search."),
        profile.join("Cache/No_Vary_Search "), profile.join("cache/No_Vary_Search"),
        profile.with_file_name("Profile 1").join(NO_VARY_SEARCH_PATH), Path::new("non-data").join(&exact)] {
        assert!(!scope.excludes_directory(&other), "{other:?}");
    }
    for person in ["a".repeat(63), "A".repeat(64), "g".repeat(64)] {
        let other = Path::new("identities").join(person).join("browser-profile/EBWebView/Default").join(NO_VARY_SEARCH_PATH);
        assert!(!scope.excludes_directory(&other), "{other:?}");
    }
}

#[test]
fn internal_identity_webview_v3_adds_only_exact_shared_dictionary_database_files() {
    let scope = BackupDataScope::IdentityWebviewLocalExceptionsV3;
    assert_existing_exceptions(scope);
    let profile = profile_root(Path::new(""));
    assert!(scope.excludes_directory(&profile.join(NO_VARY_SEARCH_PATH)));
    for leaf in SHARED_DICTIONARY_DB_FILES {
        let file = profile.join(leaf);
        assert!(scope.excludes_file(&file));
        assert!(!scope.excludes_directory(&file));
        for older in [BackupDataScope::Full, BackupDataScope::IdentityWebviewLocalExceptionsV1,
            BackupDataScope::IdentityWebviewLocalExceptionsV2] {
            assert!(!older.excludes_file(&file));
        }
        assert!(!scope.excludes_file(&profile.with_file_name("Profile 1").join(leaf)));
        assert!(!scope.excludes_file(&Path::new("non-data").join(&file)));
    }
    for leaf in ["Shared Dictionary/db.bak", "Shared Dictionary/db-journal-old", "Shared Dictionary/db-wal.tmp",
        "Shared Dictionary/DB", "Shared Dictionary/db.", "Shared Dictionary/db ", "shared dictionary/db",
        "Shared Dictionary", "Shared Dictionary/cache/db", "Network/db", "db"] {
        assert!(!scope.excludes_file(&profile.join(leaf)), "{leaf}");
    }
    for person in ["a".repeat(63), "A".repeat(64), "g".repeat(64)] {
        let other = Path::new("identities").join(person).join("browser-profile/EBWebView/Default");
        assert!(!scope.excludes_file(&other.join(SHARED_DICTIONARY_DB_FILES[0])));
    }
}

#[cfg(windows)]
pub(crate) struct DenyFixtureRead(PathBuf);

#[cfg(windows)]
impl DenyFixtureRead {
    pub(crate) fn new(path: &Path, attributes: bool) -> Self {
        let mask = if attributes { "*S-1-1-0:(RD,RA)" } else { "*S-1-1-0:(RD)" };
        Self::set(path, ["/deny", mask]).expect("set deny only on owned fixture member");
        Self(path.to_path_buf())
    }

    fn set(path: &Path, args: [&str; 2]) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        let tool = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot")).join("System32/icacls.exe");
        let result = std::process::Command::new(tool).arg(crate::tree::robocopy_path(path)?)
            .args(args).creation_flags(0x0800_0000).output().map_err(|error| error.to_string())?;
        if result.status.success() { Ok(()) } else {
            Err(format!("icacls: {:?}: {}", result.status, String::from_utf8_lossy(&result.stderr)))
        }
    }
}

#[cfg(windows)]
impl Drop for DenyFixtureRead {
    fn drop(&mut self) {
        if let Err(error) = Self::set(&self.0, ["/remove:d", "*S-1-1-0"]) {
            eprintln!("fixture DACL cleanup failed: {error}");
        }
    }
}

#[cfg(windows)]
pub(crate) fn fixture_junction(link: &Path, target: &Path) {
    use std::os::windows::process::CommandExt;
    let tool = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let result = std::process::Command::new(tool)
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:YICHEN_SCOPE_LINK -Target $env:YICHEN_SCOPE_TARGET | Out-Null"])
        .env("YICHEN_SCOPE_LINK", crate::tree::robocopy_path(link).unwrap())
        .env("YICHEN_SCOPE_TARGET", crate::tree::robocopy_path(target).unwrap())
        .creation_flags(0x0800_0000).output().expect("create owned junction fixture");
    assert!(result.status.success(), "junction fixture: {}", String::from_utf8_lossy(&result.stderr));
}

#[cfg(windows)]
#[test]
fn internal_identity_webview_cache_scope_only_omits_reviewed_live_members() {
    use crate::tree;
    use std::fs;
    let scope = BackupDataScope::IdentityWebviewLocalExceptionsV1;
    let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("fixture boundary");
    let root = boundary.join(format!(".webview-data-scope-{}", crate::new_session_id()));
    fs::create_dir(&root).unwrap();
    struct Fixture(PathBuf, PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            assert!(tree::canonical_root(&self.0).unwrap().starts_with(&self.1));
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let fixture = Fixture(root, boundary);
    let data = fixture.0.join("data");
    let target = fixture.0.join("backup");
    let profile = profile_root(&data);
    let target_profile = profile_root(&target);
    let private = tree::create_private_copy_target(&target).unwrap();
    for leaf in CACHE_PATHS {
        fs::create_dir_all(profile.join(leaf)).unwrap();
        fs::write(profile.join(leaf).join("opaque.bin"), b"disk cache").unwrap();
    }
    let no_vary_search = profile.join(NO_VARY_SEARCH_PATH);
    fs::create_dir(&no_vary_search).unwrap();
    fs::write(no_vary_search.join("entry.bin"), b"protected by v1").unwrap();
    fs::create_dir_all(profile.join("Network")).unwrap();
    for leaf in NETWORK_TEMPS { fs::write(profile.join(leaf), b"network temp").unwrap(); }
    let cookie = profile.join("Network/Cookies");
    fs::write(&cookie, b"saved login").unwrap();
    fs::write(profile.join("History"), b"history").unwrap();
    fs::write(profile.join("Network/TransportSecurity"), b"live network security").unwrap();
    fs::create_dir_all(data.join("unknown/empty")).unwrap();
    let unknown = data.join("unknown/record.tmp");
    fs::write(&unknown, b"unknown owner").unwrap();

    let cache_fences = CACHE_PATHS.map(|leaf| DenyFixtureRead::new(&profile.join(leaf), true));
    let temp_fences = NETWORK_TEMPS.map(|leaf| DenyFixtureRead::new(&profile.join(leaf), true));
    for leaf in CACHE_PATHS { assert_eq!(fs::read_dir(profile.join(leaf)).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied); }
    for leaf in NETWORK_TEMPS { assert_eq!(fs::read(profile.join(leaf)).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied); }
    assert!(tree::inventory(&data, true).is_err(), "historical whole Data scope is not relaxed");
    let denied = DenyFixtureRead::new(&no_vary_search, false);
    let error = tree::live_data_shape(&data, scope).unwrap_err();
    assert!(error.contains("maintenance.directory_unreadable") && error.contains("No_Vary_Search"), "{error}");
    drop(denied);
    for member in [&cookie, &unknown] {
        let fence = DenyFixtureRead::new(member, false);
        assert!(tree::copy_scoped_cold_data(&data, &target, &private, scope).unwrap_err().contains("maintenance.file_unreadable"));
        assert!(fs::read_dir(&target).unwrap().next().is_none());
        drop(fence);
    }

    tree::copy_scoped_cold_data(&data, &target, &private, scope).expect("exact source-only exclusions");
    let relative = |leaf: &str| profile.join(leaf).strip_prefix(&data).unwrap().to_str().unwrap().replace('\\', "/");
    let (_, retained) = tree::live_data_inventory(&data, scope).unwrap();
    assert_eq!(retained.directories, CACHE_PATHS.map(relative));
    assert_eq!(retained.files, NETWORK_TEMPS.map(relative));
    assert_eq!(fs::read(target_profile.join(NO_VARY_SEARCH_PATH).join("entry.bin")).unwrap(), b"protected by v1");
    assert_eq!(fs::read(target_profile.join("Network/Cookies")).unwrap(), b"saved login");
    assert_eq!(fs::read(target_profile.join("History")).unwrap(), b"history");
    assert_eq!(fs::read(target_profile.join("Network/TransportSecurity")).unwrap(), b"live network security");
    assert_eq!(fs::read(target.join("unknown/record.tmp")).unwrap(), b"unknown owner");
    assert!(target.join("unknown/empty").is_dir());
    for leaf in CACHE_PATHS {
        assert!(!target_profile.join(leaf).exists());
        assert_eq!(fs::read_dir(profile.join(leaf)).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
    }
    for leaf in NETWORK_TEMPS {
        assert!(!target_profile.join(leaf).exists());
        assert_eq!(fs::read(profile.join(leaf)).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
    }
    drop(temp_fences);
    drop(cache_fences);
    for leaf in CACHE_PATHS { assert_eq!(fs::read(profile.join(leaf).join("opaque.bin")).unwrap(), b"disk cache"); }
    for leaf in NETWORK_TEMPS { assert_eq!(fs::read(profile.join(leaf)).unwrap(), b"network temp"); }

    let alias = profile.join("ordinary.bin");
    fs::hard_link(profile.join(NETWORK_TEMPS[0]), &alias).unwrap();
    assert!(tree::live_data_inventory(&data, scope).unwrap_err().contains("maintenance.hard_link_not_supported"));
    fs::remove_file(alias).unwrap();

    let other_data = fixture.0.join("junction-data");
    let v2 = BackupDataScope::IdentityWebviewLocalExceptionsV2;
    let v3 = BackupDataScope::IdentityWebviewLocalExceptionsV3;
    for (scope, leaf, target_leaf) in [(scope, CACHE_PATHS[0], CACHE_PATHS[0]),
        (v2, NO_VARY_SEARCH_PATH, NO_VARY_SEARCH_PATH), (v3, SHARED_DICTIONARY_DB_FILES[0], CACHE_PATHS[1])] {
        let junction = profile_root(&other_data).join(leaf);
        fs::create_dir_all(junction.parent().unwrap()).unwrap();
        fixture_junction(&junction, &profile.join(target_leaf));
        let probe = tree::live_data_inventory(&other_data, scope);
        fs::remove_dir(&junction).unwrap();
        assert!(probe.unwrap_err().contains("maintenance.link_not_supported"));
    }
    fs::write(profile_root(&other_data).join(NO_VARY_SEARCH_PATH), b"ordinary file").unwrap();
    let (contents, retained) = tree::live_data_inventory(&other_data, v2).unwrap();
    assert!(retained.is_empty());
    assert_eq!(contents.files.len(), 1);
    assert!(contents.files[0].path.ends_with(NO_VARY_SEARCH_PATH));

    let same_name_directory = profile_root(&other_data).join(SHARED_DICTIONARY_DB_FILES[0]);
    fs::create_dir(&same_name_directory).unwrap();
    fs::write(same_name_directory.join("owner.bin"), b"not a cache database").unwrap();
    let (contents, retained) = tree::live_data_inventory(&other_data, v3).unwrap();
    assert!(retained.is_empty());
    assert!(contents.files.iter().any(|file| file.path.ends_with("Shared Dictionary/db/owner.bin")));
}
