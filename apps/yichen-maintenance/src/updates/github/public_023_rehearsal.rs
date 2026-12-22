//! Inert, synthetic desktop upgrade. Only the HTTP peer, external executables and signer are fixtures.
use super::*;
use crate::manifest::{PortableRelease, RELEASE_MANIFEST, p17_bootstrap::append_public_forward_fixture};
use crate::updates::{CONFIG_FILE, tests::{archived_fixture, note, seal_update_fixture}};
use base64::{engine::general_purpose::STANDARD, Engine};
use blake2::{Blake2b512, Digest};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::Sha256;
use std::{fs, io::Cursor, path::Path};

mod delta_rolling;

fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

// Generate authentic prehashed minisign envelopes for the exact bytes sealed in this run.
fn sign(key: &SigningKey, bytes: &[u8]) -> Vec<u8> {
    let sig = key.sign(&Blake2b512::digest(bytes)).to_bytes();
    let trusted = "synthetic rehearsal";
    let global = key.sign(&[sig.as_slice(), trusted.as_bytes()].concat());
    format!("untrusted comment: test key\n{}\ntrusted comment: {trusted}\n{}\n",
        STANDARD.encode([b"EDtest0223".as_slice(), &sig].concat()), STANDARD.encode(global.to_bytes())).into_bytes()
}

fn delta_controls(root: &Path, release: &PortableRelease) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let manifest = fs::read(root.join(RELEASE_MANIFEST)).unwrap();
    let mut files = Vec::new();
    let mut volume = Vec::new();
    let mut inventory = release.program_files.iter().collect::<Vec<_>>();
    inventory.sort_by(|a,b| a.path.cmp(&b.path));
    for file in inventory {
        files.push(json!({"path":file.path,"size_bytes":file.size_bytes,"sha256":file.sha256,
            "asset":"delta-001.bin","offset":volume.len()}));
        volume.extend(fs::read(root.join(&file.path)).unwrap());
    }
    let index = json!({"schema_version":1,"kind":"yichen_file_delta_v1","procedure_id":null,
        "target":{"version":release.version,"build_id":release.build_id,"manifest_sha256":release.manifest_sha256(),
                  "manifest_size_bytes":manifest.len()},
        "assets":[{"name":"delta-001.bin","size_bytes":volume.len(),"sha256":sha(&volume)}],"files":files});
    (serde_json::to_vec(&index).unwrap(), manifest, volume)
}

#[test]
fn public_022_to_023_signed_delta_reviews_resumes_and_commits_without_changing_owner_data() {
    signed_delta("0.2.2", "0.2.3", true);
}

#[test]
fn public_same_contract_signed_delta_keeps_both_identities_and_their_cold_backup() {
    signed_delta("0.2.4", "0.2.5", false);
}

fn signed_delta(from: &str, to: &str, additive: bool) {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("source");
    let target = temp.path().join("next");
    let key = SigningKey::from_bytes(&[0x73; 32]); // test-only; never read any publisher key
    let config = UpdateConfig { schema_version:1, repository:download::GITHUB_REPOSITORY.into(),
        repository_id: Some(42), app_id:Some(1), client_id:Some("Iv1.rehearsal".into()),
        minisign_public_key:Some(STANDARD.encode([b"Edtest0223".as_slice(), key.verifying_key().as_bytes()].concat())) };
    for root in [&base, &target] {
        fs::create_dir_all(root.join("runtime/maintenance")).unwrap();
        tree::write_json(&root.join(CONFIG_FILE), &config).unwrap();
    }
    let previous = seal_update_fixture(&base, from, vec!["a".repeat(64)]);
    let a = b"first changed member";
    let b = b"second changed member";
    fs::write(target.join("aaa-one.bin"), a).unwrap();
    fs::write(target.join("aaa-two.bin"), b).unwrap();
    let release = seal_update_fixture(&target, to, vec![previous.build_id.clone().unwrap()]);
    let release = if additive { append_public_forward_fixture(&previous, release, &target) } else { release };
    // Opaque owner content, not a database mock that could silently regenerate missing rows.
    let witnesses = [
        ("owner-witness.bin", b"opaque original".as_slice()),
        ("identities/first/notes/lesson.txt", b"first identity"),
        ("identities/second/notes/lesson.txt", b"second identity"),
        ("identities/first/runtime_state/beichen_hub/history.sqlite3", b"\x00\xffinert history"),
        ("identities/second/workbench/attachments/two.bin", b"\x11\x00\x22"),
        ("unregistered-owner/future.bin", b"new schema not required"),
        ("unregistered-owner/empty-file", b""),
    ];
    for (name, bytes) in witnesses {
        let path = base.join("data").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    fs::create_dir(base.join("data/unregistered-owner/empty-dir")).unwrap();
    let user_resource = base.join("resource-data/original.bin");
    fs::create_dir(user_resource.parent().unwrap()).unwrap();
    fs::write(&user_resource, b"external user resource").unwrap();
    let source = ManagedContext::open(&base.canonicalize().unwrap()).unwrap();
    let config = UpdateConfig::read(&source).unwrap();
    let access = release_access(&config, || Ok(json!({"id":42,"full_name":config.repository,"private":false})),
        || panic!("public repository must not load credentials")).unwrap();
    assert!(access.token().is_none());
    let mut notice = note();
    notice.version.clone_from(&release.version);
    notice.build_id = release.build_id.clone().unwrap();
    notice.manifest_sha256 = release.manifest_sha256().unwrap().into();
    notice.supported_sources = vec![source.build_id.clone()];
    notice.source_manifest_sha256 = previous.manifest_sha256().map(str::to_owned);
    notice.dependency_lock_sha256 = sha(b"inert program member");
    notice.official_provider_ids.push("yichen.workbench.use_guide".into());
    notice.user_data_changes.push("Existing user data is preserved.".into());
    notice.program = archived_fixture(&temp.path().join("program.zip"), &target, &release);
    let raw_note = serde_json::to_vec(&notice).unwrap();
    let (index, manifest, volume) = delta_controls(&target, &release);
    let objects = BTreeMap::from([
        ("update.json.minisig", sign(&key, &raw_note)), ("update.json", raw_note),
        (delta_plan::SIGNATURE_NAME, sign(&key, &index)), (delta_plan::INDEX_NAME, index),
        (delta_plan::MANIFEST_NAME, manifest), ("delta-001.bin", volume),
    ]);
    let assets = objects.iter().enumerate().map(|(i,(name, bytes))| json!({"id":i+1,"name":name,
        "size":bytes.len(),"state":"uploaded","digest":format!("sha256:{}",sha(bytes))})).collect::<Vec<_>>();
    let public_asset = |version: &str, asset: &Asset| {
        assert!(matches!(access.asset(version, asset), GitHubAsset::Public {version, name} if version == to && name == asset.name));
        Ok(objects[asset.name.as_str()].clone())
    };
    let signed = read_signed_release(&config, json!({"draft":false,"prerelease":false,"tag_name":format!("v{to}"),"assets":assets}),
        true, public_asset).unwrap();
    let (signed, delta) = select_upgrade(&source, signed, |_,_| panic!("direct edge"), |_| panic!("no bridge"), |candidate| {
        let delta = SignedDelta::read_from(&config, candidate, |asset| public_asset(&candidate.note.version, asset))?;
        delta.require_transition(&source)?;
        Ok(LocalSupport::Admitted(delta))
    }).unwrap().unwrap();
    let first = delta.index.files().iter().find(|f| f.path == "aaa-one.bin").unwrap().offset;
    let mut requests = Vec::new();
    let prepared = prepare_online_with(&source, &signed, &delta, |name, start, len| {
        assert_eq!(name, "delta-001.bin");
        assert!(matches!(access.asset(&signed.note.version, &signed.assets[name]), GitHubAsset::Public { .. }));
        requests.push((start,len));
        let bytes = &objects[name][start as usize..(start+len) as usize];
        // Drop the first response after crossing into the second member of the merged range.
        Ok(Cursor::new(if start == first {
            assert!(len >= (a.len()+b.len()) as u64, "adjacent changed members were not coalesced");
            bytes[..a.len()+3].to_vec()
        } else { bytes.to_vec() }))
    }).unwrap();
    let span = requests.iter().position(|(start,_)| *start == first).unwrap();
    let received = (a.len()+3) as u64;
    assert_eq!(requests[span+1], (first+received, requests[span].1-received));
    let LatestUpdate::Prepared(mut prepared) = prepared else { panic!("missing staged target") };
    let journal = package::apply_rehearsal(&source, &mut prepared).unwrap();
    assert_eq!(journal.phase, crate::MaintenancePhase::ActivatedWithoutDataMigration, "{:?}", journal.error_code);
    let active = ManagedContext::open(&source.installation_root).unwrap();
    assert_eq!((active.version.as_str(), &active.build_id), (to, &notice.build_id));
    assert_eq!(fs::read(active.resource_root.join("aaa-one.bin")).unwrap(), a);
    assert_eq!(fs::read(active.resource_root.join("aaa-two.bin")).unwrap(), b);
    assert_eq!(active.data_root, source.data_root);
    let backup = prepared.request.journal_path().with_file_name("old-data");
    for root in [&active.data_root, &backup] {
        for (name, bytes) in witnesses {
            assert_eq!(fs::read(root.join(name)).unwrap(), bytes, "{name}");
        }
        assert!(root.join("unregistered-owner/empty-dir").is_dir());
    }
    assert_eq!(fs::read(user_resource).unwrap(), b"external user resource");
    assert!(!backup.join("resource-data").exists());
    assert!(!active.resource_root.join("resource-data").exists());
    assert!(!source.data_root.join(crate::PENDING_FILE).exists());
}
