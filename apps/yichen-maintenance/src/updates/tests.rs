use super::*;
use crate::managed::{archive, download};
use std::{fs, path::PathBuf, io::Write};
use std::sync::atomic::{AtomicU64, Ordering};
use sha2::{Digest, Sha256};
use package::{ProgramArchive, ProgramPart, ReleaseNote};

pub(super) fn note() -> ReleaseNote {
    ReleaseNote { schema_version:1,platform:"windows-x86_64".into(),version:"0.1.2".into(),build_id:"b".repeat(64),
        supported_sources:vec!["a".repeat(64)],source_manifest_sha256:None,
        notice:"Whole program update".into(),known_risks:vec![],preserve_policy:"all_user_data_and_external_dependencies".into(),
        user_data_changes:vec![],official_provider_ids:OFFICIAL_IDS.iter().map(|s| s.to_string()).collect(),dependency_lock_sha256:"c".repeat(64),manifest_sha256:"d".repeat(64),
        program:ProgramArchive { format:"zip".into(),name:"program.zip".into(),size_bytes:1,sha256:"e".repeat(64),expanded_size_bytes:2,
            parts:vec![ProgramPart { name:"program.zip".into(),size_bytes:1,sha256:"e".repeat(64) }] } }
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("yc-update-fixture-{}-{attempt}", crate::new_session_id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn directory(&self, name: &str) -> PathBuf { let path=self.0.join(name);fs::create_dir(&path).unwrap();path.canonicalize().unwrap() }
}
impl Drop for Temp { fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); } }
fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

#[cfg(windows)]
pub(super) fn seal_update_fixture(root: &Path, version: &str, from: Vec<String>) -> crate::manifest::PortableRelease {
    use crate::activation::{REQUIRED_ROOT_SCRIPTS, SHORT_STARTUP_PROTOCOL};
    use crate::manifest::{PortableRelease, RELEASE_MANIFEST, fast_program::STARTUP_MEMBERS};
    for name in STARTUP_MEMBERS.into_iter().chain(REQUIRED_ROOT_SCRIPTS)
        .chain(["release-source-inputs.json", crate::managed::deps::LOCK_FILE]) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"inert program member").unwrap();
    }
    crate::tree::write_json(&root.join(RELEASE_MANIFEST), &serde_json::json!({
        "schema_version":1,"product":"\u{6613}\u{8fb0}","version":version,"platform":"windows-x86_64",
        "executable":"yichen.exe","data_directory":"data","distribution":"portable-release",
        "package_profile":"internal","release_channel":"internal","release_role":"update"
    })).unwrap();
    PortableRelease::seal_with_startup_protocol(root, "test-only".into(), None, from, SHORT_STARTUP_PROTOCOL).unwrap();
    PortableRelease::read(root).unwrap()
}

#[cfg(windows)]
pub(super) fn archived_fixture(path: &Path, root: &Path, target: &crate::manifest::PortableRelease)
    -> ProgramArchive {
    use crate::manifest::RELEASE_MANIFEST;
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let mut expanded = 0;
    for name in target.program_files.iter().map(|file| file.path.as_str()).chain([RELEASE_MANIFEST]) {
        let bytes = fs::read(root.join(name)).unwrap();
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(&bytes).unwrap();
        expanded += bytes.len() as u64;
    }
    drop(zip.finish().unwrap());
    let bytes = fs::read(path).unwrap();
    let size = bytes.len() as u64;
    let sha = hash(&bytes);
    ProgramArchive { format:"zip".into(), name:"program.zip".into(), size_bytes:size,
        sha256:sha.clone(), expanded_size_bytes:expanded,
        parts:vec![ProgramPart {name:"program.zip".into(), size_bytes:size, sha256:sha}] }
}

#[cfg(windows)]
#[test]
fn internal_forward_edge_check_requires_its_sealed_source_updater_and_leaves_no_data() {
    use crate::manifest::HELPER_PATH;
    let temp = Temp::new();
    let base = temp.directory("base");
    let candidate = temp.directory("candidate");
    let alternate = temp.directory("alternate");
    let version = env!("CARGO_PKG_VERSION");
    let next = semver::Version::parse(version).unwrap();
    // The forward reader must not admit the reserved local Setup edge.
    let helper = base.join(HELPER_PATH);
    let source = seal_update_fixture(&base, version, vec!["a".repeat(64)]);
    if version == "0.2.5" {
        let local = temp.directory("local");
        seal_update_fixture(&local, "0.2.6", vec![source.build_id.clone().unwrap()]);
        assert_eq!(check_forward_edge_with_updater(&base, &local, &helper).unwrap_err(),
            "maintenance.local_026_verified_setup_required");
        assert!(!local.join("data").exists());
    }
    let step = if version == "0.2.5" { 2 } else { 1 };
    let next = format!("{}.{}.{}", next.major, next.minor, next.patch + step);
    let target = seal_update_fixture(&candidate, &next, vec![source.build_id.clone().unwrap()]);
    let receipt = check_forward_edge_with_updater(&base, &candidate, &helper).unwrap();
    assert_eq!(receipt.status, "metadata_compatible_only");
    assert_eq!(receipt.source_manifest_sha256, source.manifest_sha256().unwrap());
    assert_eq!(receipt.target_manifest_sha256, target.manifest_sha256().unwrap());
    assert_eq!(receipt.source_updater_sha256, hash(b"inert program member"));
    seal_update_fixture(&alternate, version, vec!["b".repeat(64)]);
    assert_eq!(check_forward_edge_with_updater(&alternate, &candidate, &helper).unwrap_err(),
        "maintenance.compatible_combination_not_approved");
    fs::write(&helper, b"different updater image").unwrap();
    assert_eq!(check_forward_edge_with_updater(&base, &candidate, &helper).unwrap_err(),
        "maintenance.update.source_updater_unproved");
    assert!(!base.join("data").exists() && !candidate.join("data").exists());
}

#[cfg(windows)]
#[test]
fn offline_successor_carries_exact_authorization_to_preview_without_starting_a_transaction() {
    let temp = Temp::new();
    let base = temp.directory("base");
    let candidate = temp.directory("candidate");
    let assets = temp.directory("assets");
    let previous = seal_update_fixture(&base, "0.2.0", vec!["f".repeat(64)]);
    let target = seal_update_fixture(&candidate, "4.19.2", vec![previous.build_id.clone().unwrap()]);
    fs::create_dir(base.join("data")).unwrap();
    let context = ManagedContext::open(&base).unwrap();
    let path = assets.join("program.zip");
    let mut release = note();
    release.version.clone_from(&target.version);
    release.build_id = target.build_id.clone().unwrap();
    release.manifest_sha256 = target.manifest_sha256().unwrap().into();
    release.supported_sources = vec![context.build_id.clone()];
    release.source_manifest_sha256 = previous.manifest_sha256().map(str::to_owned);
    release.dependency_lock_sha256 = hash(b"inert program member");
    release.program = archived_fixture(&path, &candidate, &target);
    // Exact note signature verification is covered independently with both archived signers' notes.
    let authorization = package::authorize_signed_desktop(&context, &release).unwrap();
    assert!(authorization.require_manifests(&previous, &previous).is_err());
    let prepared = package::prepare_local(&context, &release, &assets, authorization).unwrap();
    assert_eq!(prepared.request.expected_build_id, release.build_id);
    assert_eq!(crate::inspect_request(&prepared.request).unwrap_err(), package::DESKTOP_REQUIRED);
    assert!(!prepared.request.journal_path().exists() && !context.data_root.join(crate::PENDING_FILE).exists());
}

#[test]
fn signed_notice_accepts_additions_without_granting_any_migration_authority() {
    let mut value=note(); assert!(value.validate().is_ok());
    value.official_provider_ids.push("yichen.workbench.use_guide".into());
    value.user_data_changes.push("Existing data is kept; new options start empty.".into());
    value.official_provider_ids.reverse();
    value.validate().unwrap();

    for text in ["".into(), "\u{001b}[31m".into(), "x".repeat(4097)] {
        let mut value=note(); value.user_data_changes.push(text); assert!(value.validate().is_err());
    }
    value=note(); value.user_data_changes = vec!["description".into(); 33]; assert!(value.validate().is_err());
    value=note(); value.preserve_policy="replace_all_user_data".into(); assert!(value.validate().is_err());
    value=note();value.official_provider_ids.push("user.ability".into());assert!(value.validate().is_err());
    value=note();value.official_provider_ids.push("beichen..ability".into());assert!(value.validate().is_err());
    value=note();value.official_provider_ids.push(OFFICIAL_IDS[0].into());assert!(value.validate().is_err());
    value=note();value.official_provider_ids.pop();assert!(value.validate().is_err());
    value=note();value.official_provider_ids.extend((0..60).map(|id| format!("yichen.new.guide_{id}")));
    assert!(value.validate().is_err());
    value=note();value.official_provider_ids[0]="同名用户能力".into();assert!(value.validate().is_err());
    let mut raw=serde_json::to_value(note()).unwrap();raw["sql"]=serde_json::json!("DROP TABLE anything");
    assert!(serde_json::from_value::<ReleaseNote>(raw).is_err());
}

#[test]
fn server_note_can_declare_exact_sources_or_repair_only_at_any_version() {
    let mut value = note();
    assert!(!serde_json::to_value(&value).unwrap().as_object().unwrap().contains_key("source_manifest_sha256"));
    value.version = "0.2.0".into();
    assert!(value.validate().is_ok());
    value.source_manifest_sha256 = Some("f".repeat(64));
    assert!(value.validate().is_ok());
    value.supported_sources.push("4".repeat(64));
    assert!(value.validate().is_err());
    value.supported_sources.pop();
    for version in ["0.1.9", "0.3.1", "2.10.0"] {
        value.version = version.into();
        assert!(value.validate().is_ok(), "{version}");
    }
    value.version = "0.2.0".into();
    value.supported_sources.clear();
    assert!(value.validate().is_err(), "a legacy digest needs the singleton source");
    value.source_manifest_sha256 = None;
    value.validate().unwrap();
    let mut wire = serde_json::to_value(&value).unwrap();
    assert!(!wire.as_object().unwrap().contains_key("source_manifest_sha256"));
    wire["source_manifest_sha256"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<ReleaseNote>(wire).is_err());
    for version in ["0.1.9", "0.2.1", "0.3.1", "2.10.0"] {
        value.version = version.into();
        assert!(value.validate().is_ok(), "{version} can be available only for repair");
    }
}

#[test]
fn returned_journal_is_not_equivalent_to_committed_update() {
    use crate::MaintenancePhase::*;
    assert!(package::require_committed(&ActivatedWithoutDataMigration,None).is_ok());
    for phase in [RolledBack,AwaitingOwnerValidation,Blocked,PreservingFailedState] {
        assert!(package::require_committed(&phase,None).is_err());
    }
    assert!(package::require_committed(&ActivatedWithoutDataMigration,Some("cleanup failed")).is_err());
}

#[test]
fn shipped_update_config_pins_the_registered_read_only_app() {
    let raw: serde_json::Value = serde_json::from_str(include_str!("../../../../assets/maintenance/update.json")).unwrap();
    let mut config: UpdateConfig = serde_json::from_value(raw).unwrap();
    assert_eq!(config.repository, "fubukinoneco/yichen");
    assert_eq!(config.repository_id, Some(1446563169));
    assert_eq!(config.app_id, Some(5663968));
    assert_eq!(config.client_id.as_deref(), Some("Iv23li6SjJAMg8iIxEup"));
    assert!(config.minisign_public_key.is_some());
    config.require_configured().unwrap();
    assert!(package::verify_note(&config, b"{}", b"not a signature").is_err());

    config.repository = "fubukinoneco/yichen-releases".into();
    assert_eq!(config.validate().unwrap_err(), "maintenance.update.config_invalid");
}

#[test]
fn incomplete_update_config_still_refuses_online_release() {
    let original: serde_json::Value = serde_json::from_str(include_str!("../../../../assets/maintenance/update.json")).unwrap();
    for field in ["repository_id", "app_id", "client_id", "minisign_public_key"] {
        let mut raw = original.clone();
        raw[field] = serde_json::Value::Null;
        let config: UpdateConfig = serde_json::from_value(raw).unwrap();
        assert_eq!(config.require_configured().unwrap_err(), "maintenance.update.release_not_configured", "{field}");
    }
}

#[test]
fn upstream_minisign_vector_interoperates_and_rejects_tampering() {
    let key="RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    let signature="untrusted comment: signature from minisign secret key\nRUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\ntrusted comment: timestamp:1633700835\tfile:test\tprehashed\nwLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";
    let public=minisign_verify::PublicKey::from_base64(key).unwrap();
    let signature=minisign_verify::Signature::decode(signature).unwrap();
    assert!(public.verify(b"test",&signature,false).is_ok());
    assert!(public.verify(b"changed",&signature,false).is_err());
}

#[test]
fn split_sequence_rejects_missing_mixed_truncated_and_oversized_parts() {
    let temp=Temp::new();let a=temp.0.join("program.zip.001");let b=temp.0.join("program.zip.002");
    fs::write(&a,b"first").unwrap();fs::write(&b,b"second").unwrap();
    let program=ProgramArchive { format:"7zip_split_zip".into(),name:"program.zip".into(),size_bytes:11,sha256:hash(b"firstsecond"),expanded_size_bytes:20,
        parts:vec![ProgramPart{name:"program.zip.001".into(),size_bytes:5,sha256:hash(b"first")},ProgramPart{name:"program.zip.002".into(),size_bytes:6,sha256:hash(b"second")}] };
    assert!(package::assemble(&program,&[a.clone()],&temp.0.join("missing.zip")).is_err());
    assert!(package::assemble(&program,&[b.clone(),a.clone()],&temp.0.join("mixed.zip")).is_err());
    package::assemble(&program,&[a.clone(),b.clone()],&temp.0.join("good.zip")).unwrap();
    fs::write(&b,b"secon").unwrap();
    assert!(package::assemble(&program,&[a,b],&temp.0.join("short.zip")).is_err());
    let mut n=note();n.program=program;n.program.parts[1].size_bytes=download::MAX_ASSET+1;assert!(n.validate().is_err());
}

#[test]
fn assembly_authenticates_copied_parts_and_total_without_overwriting() {
    let temp = Temp::new();
    let part = temp.0.join("program.zip");
    fs::write(&part, b"whole archive bytes").unwrap();
    let bytes = fs::read(&part).unwrap();
    let program = ProgramArchive { format:"zip".into(), name:"program.zip".into(),
        size_bytes:bytes.len() as u64, sha256:hash(&bytes), expanded_size_bytes:100,
        parts:vec![ProgramPart { name:"program.zip".into(), size_bytes:bytes.len() as u64, sha256:hash(&bytes) }] };
    for change in ["part_digest", "whole_digest", "whole_size"] {
        let mut bad = program.clone();
        match change {
            "part_digest" => bad.parts[0].sha256 = "a".repeat(64),
            "whole_digest" => bad.sha256 = "b".repeat(64),
            _ => bad.size_bytes += 1,
        }
        assert_eq!(package::assemble(&bad, &[part.clone()], &temp.0.join(change)).unwrap_err(),
            "maintenance.download.integrity_failed", "{change}");
    }
    let existing = temp.0.join("existing.zip");
    fs::write(&existing, b"must remain").unwrap();
    assert_eq!(package::assemble(&program, &[part.clone()], &existing).unwrap_err(), "maintenance.update.staging_conflict");
    assert_eq!(fs::read(existing).unwrap(), b"must remain");
    let output = temp.0.join("assembled.zip");
    package::assemble(&program, &[part], &output).unwrap();
    assert_eq!(fs::read(output).unwrap(), bytes);
}

#[test]
fn archive_checks_traversal_aliases_and_expanded_limits_before_writing() {
    let temp=Temp::new();
    for (index,name) in ["../outside","folder/NUL.txt","folder/name.","folder\\file","C:/escape"].iter().enumerate() {
        let path=temp.0.join(format!("bad{index}.zip"));let mut writer=zip::ZipWriter::new(fs::File::create(&path).unwrap());
        writer.start_file(*name,zip::write::SimpleFileOptions::default()).unwrap();writer.write_all(b"bad").unwrap();writer.finish().unwrap();
        let target=temp.directory(&format!("target{index}"));assert!(archive::extract_zip(&path,&target,100,&hash(&fs::read(&path).unwrap())).is_err());
        assert_eq!(fs::read_dir(target).unwrap().count(),0);
    }
    let path=temp.0.join("good.zip");let mut writer=zip::ZipWriter::new(fs::File::create(&path).unwrap());
    writer.start_file("runtime/file.txt",zip::write::SimpleFileOptions::default()).unwrap();writer.write_all(b"content").unwrap();writer.finish().unwrap();
    let digest=hash(&fs::read(&path).unwrap());
    assert!(archive::extract_zip(&path,&temp.directory("small"),3,&digest).is_err());
    assert!(archive::extract_zip(&path,&temp.directory("wrong-hash"),7,&"a".repeat(64)).is_err());
    let target=temp.directory("safe");archive::extract_zip(&path,&target,7,&digest).unwrap();
    assert_eq!(fs::read(target.join("runtime/file.txt")).unwrap(),b"content");
}

#[test]
#[ignore = "requires an explicitly approved official 7-Zip test executable"]
fn actual_seven_zip_split_zip_reassembles_and_is_accepted_by_the_client_reader() {
    let tool=std::env::var_os("YICHEN_TEST_SEVEN_ZIP").expect("explicit test tool");
    let temp=Temp::new();let input=temp.directory("input");
    fs::write(input.join("payload.txt"),(0..8192).map(|n| (n%251) as u8).collect::<Vec<_>>()).unwrap();
    let target=temp.0.join("program.zip");
    let output=std::process::Command::new(tool).args(["a","-tzip","-mx=0","-v1k"])
        .arg(&target).arg("payload.txt").current_dir(&input).output().unwrap();
    assert!(output.status.success(),"7-Zip failed");
    let mut paths=fs::read_dir(&temp.0).unwrap().map(|e|e.unwrap().path()).filter(|p|p.file_name().unwrap().to_string_lossy().starts_with("program.zip.")).collect::<Vec<_>>();
    paths.sort();assert!(paths.len()>1);
    let mut all=Vec::new();let parts=paths.iter().map(|p| {let bytes=fs::read(p).unwrap();all.extend(&bytes);ProgramPart{
        name:p.file_name().unwrap().to_string_lossy().into(),size_bytes:bytes.len() as u64,sha256:hash(&bytes)} }).collect();
    let program=ProgramArchive{format:"7zip_split_zip".into(),name:"program.zip".into(),size_bytes:all.len() as u64,
        sha256:hash(&all),expanded_size_bytes:8192,parts};
    package::assemble(&program,&paths,&target).unwrap();
    let extracted=temp.directory("extracted");archive::extract_zip(&target,&extracted,8192,&program.sha256).unwrap();
    assert_eq!(fs::read(extracted.join("payload.txt")).unwrap(),fs::read(input.join("payload.txt")).unwrap());
}
