use super::*;
use crate::managed::{archive, download};
use std::{fs, path::PathBuf, io::Write};
use sha2::{Digest, Sha256};
use package::{ProgramArchive, ProgramPart, ReleaseNote};

fn note() -> ReleaseNote {
    ReleaseNote { schema_version:1,platform:"windows-x86_64".into(),version:"0.1.2".into(),build_id:"b".repeat(64),
        supported_sources:vec!["a".repeat(64)],notice:"Whole program update".into(),known_risks:vec![],preserve_policy:"all_user_data_and_external_dependencies".into(),
        user_data_changes:vec![],official_provider_ids:OFFICIAL_IDS.iter().map(|s| s.to_string()).collect(),dependency_lock_sha256:"c".repeat(64),manifest_sha256:"d".repeat(64),
        program:ProgramArchive { format:"zip".into(),name:"program.zip".into(),size_bytes:1,sha256:"e".repeat(64),expanded_size_bytes:2,
            parts:vec![ProgramPart { name:"program.zip".into(),size_bytes:1,sha256:"e".repeat(64) }] } }
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self { let path = std::env::temp_dir().join(format!("yc-update-fixture-{}", crate::new_session_id())); fs::create_dir(&path).unwrap(); Self(path) }
    fn directory(&self, name: &str) -> PathBuf { let path=self.0.join(name);fs::create_dir(&path).unwrap();path.canonicalize().unwrap() }
}
impl Drop for Temp { fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); } }
fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

#[test]
fn signed_notice_is_bounded_whole_program_and_five_exact_official_ids() {
    let mut value=note(); assert!(value.validate().is_ok());
    value.user_data_changes.push("arbitrary SQL".into()); assert!(value.validate().is_err());
    value=note();value.official_provider_ids.push("user.ability".into());assert!(value.validate().is_err());
    value=note();value.official_provider_ids[0]="同名用户能力".into();assert!(value.validate().is_err());
    let mut raw=serde_json::to_value(note()).unwrap();raw["sql"]=serde_json::json!("DROP TABLE anything");
    assert!(serde_json::from_value::<ReleaseNote>(raw).is_err());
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
fn shipped_update_config_pins_the_windows_repository_without_enabling_release() {
    let raw: serde_json::Value = serde_json::from_str(include_str!("../../../../assets/maintenance/update.json")).unwrap();
    for field in ["repository_id", "app_id", "client_id"] {
        assert_eq!(raw.get(field), Some(&serde_json::Value::Null), "{field}");
    }
    let mut config: UpdateConfig = serde_json::from_value(raw).unwrap();
    assert_eq!(config.repository, "fubukinoneco/yichen");
    assert!(config.minisign_public_key.is_some());
    config.validate().unwrap();
    assert_eq!(config.require_configured().unwrap_err(), "maintenance.update.release_not_configured");
    assert!(package::verify_note(&config, b"{}", b"not a signature").is_err());

    config.repository = "fubukinoneco/yichen-releases".into();
    assert_eq!(config.validate().unwrap_err(), "maintenance.update.config_invalid");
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
