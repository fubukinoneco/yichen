//! V1 signed, raw whole-file spans. No actions or remote procedures are interpreted.
use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;
use std::marker::PhantomData;

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};

use crate::{
    MaintenanceResult,
    managed::{archive, deps::LOCK_FILE, download::MAX_ASSET},
    manifest::{MAX_MANIFEST_BYTES, PortableRelease, lower_hex, valid_program_path},
};

use super::{UpdateConfig, package::ReleaseNote};

pub(super) const INDEX_NAME: &str = "update-delta.json";
pub(super) const SIGNATURE_NAME: &str = "update-delta.json.minisig";
pub(super) const MANIFEST_NAME: &str = "delta-manifest.json";
pub(super) const MAX_INDEX: u64 = 16 * 1024 * 1024;
pub(super) const MAX_SIGNATURE: u64 = 4096;

const MAX_ASSETS: usize = 100;
const MAX_FILES: usize = 250_000;
const MAX_LOCK: u64 = 2 * 1024 * 1024;
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const INDEX_INVALID: &str = "maintenance.update.delta_index_invalid";
const PACKING_INVALID: &str = "maintenance.update.delta_packing_invalid";
const SIGNATURE_INVALID: &str = "maintenance.update.signature_invalid";
const TARGET_MISMATCH: &str = "maintenance.update.delta_target_binding_mismatch";
const INVENTORY_MISMATCH: &str = "maintenance.update.delta_inventory_mismatch";
const LOCK_MISMATCH: &str = "maintenance.update.delta_dependency_lock_mismatch";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeltaTarget {
    pub(super) version: String,
    pub(super) build_id: String,
    pub(super) manifest_sha256: String,
    pub(super) manifest_size_bytes: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeltaAsset {
    pub(super) name: String,
    pub(super) size_bytes: u64,
    pub(super) sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeltaFile {
    pub(super) path: String,
    pub(super) size_bytes: u64,
    pub(super) sha256: String,
    pub(super) asset: String,
    pub(super) offset: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireIndex {
    schema_version: u32,
    kind: String,
    #[serde(deserialize_with = "object")]
    target: DeltaTarget,
    #[serde(rename = "procedure_id")]
    _procedure_id: (),
    #[serde(deserialize_with = "objects")]
    assets: Vec<DeltaAsset>,
    #[serde(deserialize_with = "objects")]
    files: Vec<DeltaFile>,
}

// Derived structs also accept positional arrays; V1 requires named records.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Record<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Record<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a named JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(Record(PhantomData))
    }
}

fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<T, D::Error> {
    Object::deserialize(deserializer).map(|value| value.0)
}

fn objects<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    Vec::<Object<T>>::deserialize(deserializer)
        .map(|rows| rows.into_iter().map(|value| value.0).collect())
}

/// In-process index evidence. It cannot be deserialized or changed by callers.
/// Source admission and the signed release-note verification remain separate.
#[derive(Debug)]
pub(super) struct DeltaIndex(WireIndex);

pub(super) fn verify_index(
    config: &UpdateConfig,
    note: &ReleaseNote,
    bytes: &[u8],
    signature: &[u8],
) -> MaintenanceResult<DeltaIndex> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_INDEX {
        return Err(INDEX_INVALID.into());
    }
    if signature.is_empty() || signature.len() as u64 > MAX_SIGNATURE {
        return Err(SIGNATURE_INVALID.into());
    }
    let key = minisign_verify::PublicKey::from_base64(
        config
            .minisign_public_key
            .as_deref()
            .ok_or("maintenance.update.release_not_configured")?,
    )
    .map_err(|_| "maintenance.update.public_key_invalid")?;
    let signature = std::str::from_utf8(signature).map_err(|_| SIGNATURE_INVALID)?;
    if !signature.starts_with("untrusted comment: ") || signature.lines().count() != 4 {
        return Err(SIGNATURE_INVALID.into());
    }
    let signature = minisign_verify::Signature::decode(signature).map_err(|_| SIGNATURE_INVALID)?;
    key.verify(bytes, &signature, false)
        .map_err(|_| SIGNATURE_INVALID)?;
    note.validate()?;
    decode_index(note, bytes)
}

fn decode_index(note: &ReleaseNote, bytes: &[u8]) -> MaintenanceResult<DeltaIndex> {
    let Object(wire) =
        serde_json::from_slice::<Object<WireIndex>>(bytes).map_err(|_| INDEX_INVALID)?;
    if wire.schema_version != 1
        || wire.kind != "yichen_file_delta_v1"
        || !(1..=MAX_MANIFEST_BYTES).contains(&wire.target.manifest_size_bytes)
        || !(1..=MAX_ASSETS).contains(&wire.assets.len())
        || !(1..=MAX_FILES).contains(&wire.files.len())
    {
        return Err(INDEX_INVALID.into());
    }
    let index = DeltaIndex(wire);
    index.require_target(note)?;
    index.validate_packing()?;
    index.require_lock(note)?;
    Ok(index)
}

impl DeltaIndex {
    pub(super) fn target(&self) -> &DeltaTarget {
        &self.0.target
    }
    pub(super) fn assets(&self) -> &[DeltaAsset] {
        &self.0.assets
    }
    pub(super) fn files(&self) -> &[DeltaFile] {
        &self.0.files
    }

    pub(super) fn bind_manifest(
        &self,
        note: &ReleaseNote,
        manifest: &[u8],
    ) -> MaintenanceResult<PortableRelease> {
        let target = self.target();
        self.require_target(note)?;
        self.require_lock(note)?;
        if manifest.len() as u64 != target.manifest_size_bytes {
            return Err(TARGET_MISMATCH.into());
        }
        let release = PortableRelease::decode_manifest(manifest)?;
        if release.manifest_sha256() != Some(target.manifest_sha256.as_str())
            || release.build_id.as_deref() != Some(target.build_id.as_str())
            || release.version != target.version
            || release.platform != note.platform
        {
            return Err(TARGET_MISMATCH.into());
        }
        release.validate_update_package()?;

        let mut sealed = release.program_files.iter().collect::<Vec<_>>();
        sealed.sort_unstable_by(|left, right| left.path.cmp(&right.path));
        if !sealed
            .into_iter()
            .map(|file| (&file.path, file.size_bytes, &file.sha256))
            .eq(self
                .files()
                .iter()
                .map(|file| (&file.path, file.size_bytes, &file.sha256)))
        {
            return Err(INVENTORY_MISMATCH.into());
        }
        Ok(release)
    }

    fn require_target(&self, note: &ReleaseNote) -> MaintenanceResult<()> {
        let target = self.target();
        // The whole-package descriptor accounts for just the sealed files and raw manifest.
        let expanded = self
            .assets()
            .iter()
            .try_fold(target.manifest_size_bytes, |size, asset| {
                size.checked_add(asset.size_bytes)
            });
        if target.version != note.version
            || target.build_id != note.build_id
            || target.manifest_sha256 != note.manifest_sha256
            || expanded != Some(note.program.expanded_size_bytes)
        {
            return Err(TARGET_MISMATCH.into());
        }
        Ok(())
    }

    fn require_lock(&self, note: &ReleaseNote) -> MaintenanceResult<()> {
        let index = self
            .files()
            .binary_search_by(|file| file.path.as_str().cmp(LOCK_FILE))
            .map_err(|_| LOCK_MISMATCH)?;
        let lock = &self.files()[index];
        if !(1..=MAX_LOCK).contains(&lock.size_bytes) || lock.sha256 != note.dependency_lock_sha256
        {
            return Err(LOCK_MISMATCH.into());
        }
        Ok(())
    }

    fn validate_packing(&self) -> MaintenanceResult<()> {
        let assets = self.assets();
        for (index, asset) in assets.iter().enumerate() {
            if asset.name != format!("delta-{:03}.bin", index + 1)
                || !(1..=MAX_ASSET).contains(&asset.size_bytes)
                || !lower_hex(&asset.sha256, 64)
            {
                return Err(PACKING_INVALID.into());
            }
        }

        let mut namespace = BTreeMap::new();
        let mut previous = None;
        let mut asset_index = 0;
        let mut offset = 0u64;
        for file in self.files() {
            if previous.is_some_and(|previous| previous >= file.path.as_str())
                || !lower_hex(&file.sha256, 64)
                || (file.size_bytes == 0 && file.sha256 != EMPTY_SHA256)
            {
                return Err(INVENTORY_MISMATCH.into());
            }
            previous = Some(file.path.as_str());
            admit_path(&file.path, &mut namespace)?;

            if file.asset != assets[asset_index].name {
                // Empty files consume no bytes, and never trigger a volume transition.
                if offset != assets[asset_index].size_bytes
                    || file.size_bytes == 0
                    || assets
                        .get(asset_index + 1)
                        .is_none_or(|next| next.name != file.asset)
                {
                    return Err(PACKING_INVALID.into());
                }
                asset_index += 1;
                offset = 0;
            }
            let asset = &assets[asset_index];
            if file.offset != offset
                || (file.size_bytes == asset.size_bytes && file.sha256 != asset.sha256)
            {
                return Err(PACKING_INVALID.into());
            }
            offset = offset
                .checked_add(file.size_bytes)
                .filter(|end| *end <= asset.size_bytes)
                .ok_or(PACKING_INVALID)?;
        }
        if asset_index + 1 != assets.len() || offset != assets[asset_index].size_bytes {
            return Err(PACKING_INVALID.into());
        }
        Ok(())
    }
}

enum ProgramEntry<'a> {
    Directory { spelling: &'a str, id: usize },
    File,
}

type ProgramNamespace<'a> = BTreeMap<(usize, String), ProgramEntry<'a>>;

fn admit_path<'a>(path: &'a str, namespace: &mut ProgramNamespace<'a>) -> MaintenanceResult<()> {
    if !archive::relative_path(path) {
        return Err(INVENTORY_MISMATCH.into());
    }
    let mut parent = 0;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let folded = part.to_lowercase().to_uppercase();
        let leaf = parts.peek().is_none();
        if matches!(part, "." | "..")
            || part.encode_utf16().count() > 255
            || reserved_device(&folded)
            || (parent == 0
                && (!valid_program_path(&folded)
                    || folded.eq_ignore_ascii_case(crate::automatic_backup::DIRECTORY)))
        {
            return Err(INVENTORY_MISMATCH.into());
        }
        // Check every ancestor as well as leaves. Two spellings of a directory,
        // or a file occupying an ancestor, cannot describe an exact Windows tree.
        let new_id = namespace.len() + 1;
        match namespace.entry((parent, folded)) {
            Entry::Vacant(entry) => {
                entry.insert(if leaf {
                    ProgramEntry::File
                } else {
                    ProgramEntry::Directory {
                        spelling: part,
                        id: new_id,
                    }
                });
                parent = new_id;
            }
            Entry::Occupied(entry) => match entry.get() {
                ProgramEntry::Directory { spelling, id } if !leaf && *spelling == part => {
                    parent = *id
                }
                _ => return Err(INVENTORY_MISMATCH.into()),
            },
        }
    }
    Ok(())
}

fn reserved_device(folded: &str) -> bool {
    let stem = folded
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    matches!(stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(suffix, "\u{b9}" | "\u{b2}" | "\u{b3}")
                    || (suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        manifest::{HELPER_PATH, fast_program::STARTUP_MEMBERS},
        updates::{
            OFFICIAL_IDS,
            package::{ProgramArchive, ProgramPart},
        },
    };
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    #[cfg(windows)]
    mod compiled_020_rehearsal;
    #[cfg(windows)]
    mod e019_rehearsal;

    const FIXTURE_LOCK: &[u8] = b"synthetic lock";

    fn hash(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn note(manifest: &str, lock: &str, expanded_size_bytes: u64) -> ReleaseNote {
        let sha256 = "e".repeat(64);
        ReleaseNote {
            schema_version: 1,
            platform: "windows-x86_64".into(),
            version: "0.1.9".into(),
            build_id: "b".repeat(64),
            supported_sources: vec!["a".repeat(64)],
            source_manifest_sha256: None,
            notice: "Synthetic release".into(),
            known_risks: vec![],
            preserve_policy: "all_user_data_and_external_dependencies".into(),
            user_data_changes: vec![],
            official_provider_ids: OFFICIAL_IDS.into_iter().map(str::to_owned).collect(),
            manifest_sha256: manifest.into(),
            dependency_lock_sha256: lock.into(),
            program: ProgramArchive {
                format: "zip".into(),
                name: "program.zip".into(),
                size_bytes: 1,
                sha256: sha256.clone(),
                expanded_size_bytes,
                parts: vec![ProgramPart {
                    name: "program.zip".into(),
                    size_bytes: 1,
                    sha256,
                }],
            },
        }
    }

    #[test]
    fn exact_index_bytes_and_trusted_comment_must_verify_before_parsing() {
        // Prehashed Minisign fixture from a test-only Ed25519 key, never a publisher key.
        const KEY: &str = "RWR5Y2RlbHRhIXbj7j2FMXe+ggBJT29mdXqvso44hvIW9S4FnyXF7dHE";
        const INDEX: &[u8] = br#"{"schema_version":1,"kind":"yichen_file_delta_v1","target":{"version":"0.1.9","build_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","manifest_sha256":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","manifest_size_bytes":3},"procedure_id":null,"assets":[{"name":"delta-001.bin","size_bytes":1,"sha256":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"}],"files":[{"path":"runtime/maintenance/dependencies.json","size_bytes":1,"sha256":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881","asset":"delta-001.bin","offset":0}]}"#;
        const SIGNATURE: &str = concat!(
            "untrusted comment: test-only key\n",
            "RUR5Y2RlbHRhIQKcbVR2aHcdOKmMYEXiAntI8Dk6plDoIffwG7OhmaYncRmZG7l0VlKkYG7c8I1mvehkEUo8WCY8OhZrXll4YgE=\n",
            "trusted comment: test-only signed v1 delta index\n",
            "1Gu8Jumt5Rl+L3XBSoMQ/RgpnXcjDzBw4xlSpgo0cqpunFKjLtt4yaGicyK6N4vGnOz9/8YvEtdi8A3a0PNsDA==\n"
        );
        let config = UpdateConfig {
            schema_version: 1,
            repository: crate::managed::download::GITHUB_REPOSITORY.into(),
            repository_id: None,
            app_id: None,
            client_id: None,
            minisign_public_key: Some(KEY.into()),
        };
        let note = note(&"d".repeat(64), &hash(b"x"), 4);
        assert_eq!(
            verify_index(&config, &note, INDEX, SIGNATURE.as_bytes())
                .unwrap()
                .files()[0]
                .path,
            LOCK_FILE
        );
        for bytes in [&b"not JSON"[..], &[INDEX, b"\n"].concat()] {
            assert_eq!(
                verify_index(&config, &note, bytes, SIGNATURE.as_bytes()).unwrap_err(),
                SIGNATURE_INVALID
            );
        }
        for signature in [
            SIGNATURE.replace("signed v1", "signed v2"),
            format!("{SIGNATURE}extra\n"),
        ] {
            assert_eq!(
                verify_index(&config, &note, INDEX, signature.as_bytes()).unwrap_err(),
                SIGNATURE_INVALID
            );
        }
        let mut other = note;
        other.build_id = "c".repeat(64);
        assert_eq!(
            verify_index(&config, &other, INDEX, SIGNATURE.as_bytes()).unwrap_err(),
            TARGET_MISMATCH
        );
    }

    fn fixture() -> (ReleaseNote, Vec<u8>, Value) {
        let mut entries = STARTUP_MEMBERS
            .into_iter()
            .map(|name| (name, b"x".as_slice()))
            .collect::<Vec<_>>();
        entries.extend([
            (LOCK_FILE, FIXTURE_LOCK),
            ("00-empty", b"".as_slice()),
            ("runtime/llm-workbench-sidecar/zzz-empty", b"".as_slice()),
            ("zz-empty", b"".as_slice()),
        ]);
        entries.sort_unstable_by_key(|(name, _)| *name);
        let mut sealed = Vec::new();
        let mut indexed = Vec::new();
        let mut payload = [Vec::new(), Vec::new()];
        for (path, bytes) in entries {
            let asset = usize::from(path >= LOCK_FILE);
            let offset = payload[asset].len();
            payload[asset].extend_from_slice(bytes);
            sealed.push(json!({"path":path,"size_bytes":bytes.len(),"sha256":hash(bytes)}));
            indexed.push(
                json!({"path":path,"size_bytes":bytes.len(),"sha256":hash(bytes),
                "asset":format!("delta-{:03}.bin", asset + 1),"offset":offset}),
            );
        }
        sealed.reverse();
        let manifest = serde_json::to_vec_pretty(&json!({
            "schema_version":2,"product":"\u{6613}\u{8fb0}","version":"0.1.9","platform":"windows-x86_64",
            "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate",
            "build_id":"b".repeat(64),"built_at_utc":"2026-11-18T00:00:00Z",
            "maintenance":{"schema_version":1,"postgres_major_version":17,"design_layout_version":5,"helper":HELPER_PATH,
                "owner_schema_matrix":{"schema_version":1,"postgres_major_version":17,"database_scopes":{
                    "workspace":{"modules":["fixture"]}}}},
            "program_files":sealed
        })).unwrap();
        let expanded = manifest.len() + payload.iter().map(Vec::len).sum::<usize>();
        let note = note(&hash(&manifest), &hash(FIXTURE_LOCK), expanded as u64);
        let assets = payload.iter().enumerate().map(|(asset, bytes)| json!({
            "name":format!("delta-{:03}.bin", asset + 1),"size_bytes":bytes.len(),"sha256":hash(bytes)
        })).collect::<Vec<_>>();
        let index = json!({"schema_version":1,"kind":"yichen_file_delta_v1","procedure_id":null,
            "target":{"version":note.version,"build_id":note.build_id,"manifest_sha256":note.manifest_sha256,
                "manifest_size_bytes":manifest.len()},"assets":assets,"files":indexed});
        (note, manifest, index)
    }

    fn decode(note: &ReleaseNote, value: &Value) -> MaintenanceResult<DeltaIndex> {
        decode_index(note, &serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn exact_manifest_binding_covers_all_files_including_empty_entries() {
        let (note, raw, value) = fixture();
        let index = decode(&note, &value).unwrap();
        let release = index.bind_manifest(&note, &raw).unwrap();
        assert_eq!(index.files().len(), release.program_files.len());
        assert_eq!(
            index
                .files()
                .iter()
                .filter(|file| file.size_bytes == 0)
                .count(),
            3
        );
        assert_eq!(
            release.manifest_sha256(),
            Some(note.manifest_sha256.as_str())
        );

        let mut tampered = raw.clone();
        let newline = raw.iter().position(|&byte| byte == b'\n').unwrap();
        tampered[newline] = b' ';
        assert_eq!(
            index.bind_manifest(&note, &tampered).unwrap_err(),
            TARGET_MISMATCH
        );

        let mut wrong_digest = value.clone();
        wrong_digest["files"][1]["sha256"] = json!("d".repeat(64));
        assert_eq!(
            decode(&note, &wrong_digest)
                .unwrap()
                .bind_manifest(&note, &raw)
                .unwrap_err(),
            INVENTORY_MISMATCH
        );

        let mut missing_empty = value;
        missing_empty["files"].as_array_mut().unwrap().pop();
        assert_eq!(
            decode(&note, &missing_empty)
                .unwrap()
                .bind_manifest(&note, &raw)
                .unwrap_err(),
            INVENTORY_MISMATCH
        );

        let mut wrong_lock = note;
        wrong_lock.dependency_lock_sha256 = "f".repeat(64);
        assert_eq!(
            index.bind_manifest(&wrong_lock, &raw).unwrap_err(),
            LOCK_MISMATCH
        );
    }

    #[cfg(windows)]
    #[test]
    fn assembly_fetches_only_same_size_damage_and_discards_failed_scratch() {
        use super::super::delta_acquire::acquire;
        use crate::{managed::ManagedContext, manifest::RELEASE_MANIFEST, tree};
        use std::{
            fs,
            path::{Path, PathBuf},
        };

        struct FixtureRoot(PathBuf);
        impl Drop for FixtureRoot {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let workspace = tree::canonical_root(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(2)
                .unwrap(),
        )
        .unwrap();
        let parent = tree::canonical_root(&std::env::temp_dir())
            .ok()
            .filter(|temp| temp.starts_with(&workspace))
            .unwrap_or_else(|| {
                let temp = workspace.join(".tmp");
                fs::create_dir_all(&temp).unwrap();
                tree::canonical_root(&temp).unwrap()
            });
        let root = parent.join(format!("yc-delta-test-{}", crate::new_session_id()));
        fs::create_dir(&root).unwrap();
        let root = FixtureRoot(root);
        let installed = root.0.join("installed");
        let target = root.0.join("target");
        fs::create_dir(&installed).unwrap();
        fs::create_dir(&target).unwrap();

        let (note, raw, value) = fixture();
        let index = decode(&note, &value).unwrap();
        let release = index.bind_manifest(&note, &raw).unwrap();
        let mut source: Value = serde_json::from_slice(&raw).unwrap();
        source["version"] = json!("0.1.8");
        source["build_id"] = json!(note.supported_sources[0]);
        let source_manifest = serde_json::to_vec(&source).unwrap();
        fs::write(installed.join(RELEASE_MANIFEST), &source_manifest).unwrap();
        const DAMAGED: &str = "runtime/file-worker/yichen-file-worker.exe";
        for file in index.files().iter().filter(|file| file.size_bytes != 0) {
            let path = installed.join(&file.path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let bytes = match file.path.as_str() {
                DAMAGED => b"y".as_slice(),
                LOCK_FILE => FIXTURE_LOCK,
                _ => b"x".as_slice(),
            };
            fs::write(path, bytes).unwrap();
        }
        let protected = [
            installed.join("data/keep"),
            installed.join("resource-data/keep"),
        ];
        for path in &protected {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"unrelated user bytes").unwrap();
        }
        let context = ManagedContext::open(&installed).unwrap();
        let span = |file: &DeltaFile| {
            (file.asset.clone(), file.offset, file.size_bytes)
        };
        let expected = span(
            index
                .files()
                .iter()
                .find(|file| file.path == DAMAGED)
                .unwrap(),
        );
        let mut requests = Vec::new();
        let mut package = acquire(&context, &note, &index, &raw, |asset, offset, size| {
            requests.push((asset.to_owned(), offset, size));
            Ok(&b"x"[..])
        })
        .unwrap();
        assert_eq!(requests.as_slice(), [expected.clone()]);
        package.extract_into(&target).unwrap();
        release.verify_program(&target).unwrap();
        assert_eq!(fs::read(target.join(RELEASE_MANIFEST)).unwrap(), raw);
        assert!(fs::read(target.join("00-empty")).unwrap().is_empty());
        drop(package);
        let scratch = context.state_root.join("delta-scratch");
        assert!(fs::read_dir(&scratch).unwrap().next().is_none());

        // A valid member digest is insufficient when the signed packing maps
        // multiple members into an asset with a conflicting whole-volume SHA.
        let mut forged = value;
        forged["assets"][0]["sha256"] = json!("f".repeat(64));
        let forged = decode(&note, &forged).unwrap();
        assert!(forged.bind_manifest(&note, &raw).is_ok());
        let error = acquire(&context, &note, &forged, &raw, |asset, offset, size| {
            assert_eq!((asset, offset, size), (expected.0.as_str(), expected.1, expected.2));
            Ok(&b"x"[..])
        }).err().expect("wrong packed digest with valid individual member bytes");
        assert_eq!(error, "maintenance.update.delta_integrity_failed");
        assert!(fs::read_dir(&scratch).unwrap().next().is_none());

        requests.clear();
        let error = acquire(&context, &note, &index, &raw, |asset, offset, size| {
            requests.push((asset.to_owned(), offset, size));
            Ok(&b"z"[..])
        })
        .err()
        .expect("same-size fetched bytes with the wrong digest");
        assert_eq!(error, "maintenance.update.delta_integrity_failed");
        assert_eq!(requests.as_slice(), [expected]);
        assert!(fs::read_dir(&scratch).unwrap().next().is_none());
        assert_eq!(
            fs::read(installed.join(RELEASE_MANIFEST)).unwrap(),
            source_manifest
        );
        assert_eq!(fs::read(installed.join(DAMAGED)).unwrap(), b"y");
        assert!(!installed.join("00-empty").exists());
        // Only the signed lock member now needs downloading. A failed response
        // must never turn a staged prefix into input for a later acquisition.
        use std::io::{self, Read};
        struct FailedRead(io::ErrorKind);
        impl Read for FailedRead {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> { Err(self.0.into()) }
        }
        fs::write(installed.join(DAMAGED), b"x").unwrap();
        fs::write(installed.join(LOCK_FILE), b"broken local lock").unwrap();
        let lock = index.files().iter().find(|file| file.path == LOCK_FILE).unwrap();
        for (case, offsets, expected_error) in [
            ("reset", vec![0, 3], None),
            ("reset before bytes", vec![0, 0], None),
            ("failure before response", vec![0, 0], None),
            ("empty response", vec![0, 0, 0, 0], Some("maintenance.update.delta_integrity_failed")),
            ("wrong tail", vec![0, 3], Some("maintenance.update.delta_integrity_failed")),
            ("exhausted", vec![0, 3, 6, 9], Some("maintenance.update.delta_read_failed")),
            ("cancelled", vec![0], Some("maintenance.update.delta_read_failed")),
            ("denied tail", vec![0, 3], Some("maintenance.update.delta_range_not_served")),
            ("surplus", vec![0], Some("maintenance.update.delta_integrity_failed")),
        ] {
            let mut seen = Vec::new();
            let result = acquire(&context, &note, &index, &raw, |asset, offset, size| -> crate::MaintenanceResult<Box<dyn Read>> {
                assert_eq!(asset, lock.asset);
                let received = offset - lock.offset;
                assert_eq!(size + received, lock.size_bytes);
                seen.push(received);
                let rest = &FIXTURE_LOCK[received as usize..];
                if case == "empty response" { return Ok(Box::new(&b""[..])); }
                if case == "surplus" { return Ok(Box::new(rest.chain(&b"x"[..]))); }
                if case == "failure before response" {
                    if seen.len() == 1 { return Err("maintenance.download.network_failed".into()); }
                    return Ok(Box::new(rest));
                }
                if case == "reset before bytes" {
                    if seen.len() == 1 {
                        return Ok(Box::new(FailedRead(io::ErrorKind::ConnectionReset)));
                    }
                    return Ok(Box::new(rest));
                }
                if received == 0 || case == "exhausted" {
                    let kind = if case == "cancelled" { io::ErrorKind::Interrupted } else { io::ErrorKind::ConnectionReset };
                    return Ok(Box::new((&rest[..3]).chain(FailedRead(kind))));
                }
                if case == "denied tail" { return Err("maintenance.update.delta_range_not_served".into()); }
                if case == "wrong tail" { return Ok(Box::new(io::Cursor::new(vec![0; rest.len()]))); }
                Ok(Box::new(rest))
            });
            assert_eq!(result.err().as_deref(), expected_error, "{case}");
            assert_eq!(seen, offsets, "{case}");
            assert!(fs::read_dir(&scratch).unwrap().next().is_none());
            assert_eq!(fs::read(installed.join(LOCK_FILE)).unwrap(), b"broken local lock");
        }
        for path in &protected {
            assert_eq!(fs::read(path).unwrap(), b"unrelated user bytes");
        }
    }

    #[test]
    fn v1_requires_named_objects_and_no_procedures_or_extra_fields() {
        let (note, _, value) = fixture();
        for field in [
            "schema_version",
            "kind",
            "procedure_id",
            "extra",
            "target",
            "assets",
            "files",
        ] {
            let mut bad = value.clone();
            match field {
                "schema_version" => bad[field] = json!(2),
                "kind" => bad[field] = json!("unknown_delta"),
                "procedure_id" => bad[field] = json!("remote_script"),
                "extra" => bad[field] = json!([]),
                "target" => bad[field]["script"] = json!("not_admitted"),
                "assets" => bad[field][0] = json!(["delta-001.bin", 1, "a".repeat(64)]),
                "files" => bad[field][0]["kind"] = json!("symlink"),
                _ => unreachable!(),
            }
            assert_eq!(decode(&note, &bad).unwrap_err(), INDEX_INVALID, "{field}");
        }
        let duplicate = format!("{{\"schema_version\":1,{}", &value.to_string()[1..]);
        assert_eq!(
            decode_index(&note, duplicate.as_bytes()).unwrap_err(),
            INDEX_INVALID
        );
        let mut missing = value;
        missing.as_object_mut().unwrap().remove("procedure_id");
        assert_eq!(decode(&note, &missing).unwrap_err(), INDEX_INVALID);
    }

    #[test]
    fn volume_spans_cannot_overlap_skip_reopen_or_leave_trailing_bytes() {
        let (mut note, _, value) = fixture();
        for mutation in [
            "gap",
            "overlap",
            "out_of_bounds",
            "backtrack",
            "bad_asset",
            "zero_switch",
        ] {
            let mut bad = value.clone();
            let files = bad["files"].as_array_mut().unwrap();
            match mutation {
                "gap" => files[1]["offset"] = json!(1),
                "overlap" => files[2]["offset"] = json!(0),
                "out_of_bounds" => files[1]["size_bytes"] = json!(u64::MAX),
                "backtrack" => files.last_mut().unwrap()["asset"] = json!("delta-001.bin"),
                "zero_switch" => files[4]["asset"] = json!("delta-002.bin"),
                "bad_asset" => bad["assets"][0]["name"] = json!("program.zip"),
                _ => unreachable!(),
            }
            assert_eq!(
                decode(&note, &bad).unwrap_err(),
                PACKING_INVALID,
                "{mutation}"
            );
        }
        let mut bad = value;
        let last = bad["assets"][1]["size_bytes"].as_u64().unwrap();
        bad["assets"][1]["size_bytes"] = json!(last + 1);
        note.program.expanded_size_bytes += 1;
        assert_eq!(decode(&note, &bad).unwrap_err(), PACKING_INVALID);
    }

    #[test]
    fn rejects_unsafe_components_and_paths_that_alias_the_same_windows_node() {
        for bad in [
            "../unsafe",
            "folder/./name",
            "folder//name",
            "folder/name.",
            "folder/name ",
            "folder/file:name",
            "Data/state",
            "resource-data/state",
            ".yu/state",
            "yichen-release-manifest.json/child",
            "SHA256SUMS.txt/child",
            "folder/CON .bin",
            "folder/lpt\u{b3}.txt",
            "folder/CONIN$",
            "folder/\u{85}unsafe",
        ] {
            assert_eq!(
                admit_path(bad, &mut BTreeMap::new()).unwrap_err(),
                INVENTORY_MISMATCH,
                "{bad}"
            );
        }
        for (first, second) in [
            ("Test", "test"),
            ("Main/first", "main/second"),
            ("file", "file/child"),
            ("dir/child", "dir"),
            ("slot/i", "slot/\u{131}"),
        ] {
            let mut namespace = BTreeMap::new();
            admit_path(first, &mut namespace).unwrap();
            assert_eq!(
                admit_path(second, &mut namespace).unwrap_err(),
                INVENTORY_MISMATCH,
                "{first}, {second}"
            );
        }
    }
}
