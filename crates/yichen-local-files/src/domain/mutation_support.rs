//! Current control-mutation support, independent of A1 grants and transfers.
//! Callers have qualified the current native browse source; effects recheck it.

use super::{
    BoundEntry, RootBinding, ServerFileAction, StoredIdentity, TrustedFileActor,
    qualify_writable_root,
};

pub(super) fn actions(
    actor: &TrustedFileActor,
    root: &RootBinding,
    entry: &BoundEntry,
) -> Vec<ServerFileAction> {
    if qualify_writable_root(root).is_err()
        || entry.root_id != root.root_id
        || entry.generation != root.security_generation
        || !same_profile(root.identity, entry.snapshot.identity)
        || (!actor.is_local_owner() && root.source_kind != crate::RootSourceKind::MappedDrive)
        || entry.path.iter().any(|part| {
            !same_profile(root.identity, part.identity) || !public_component(&part.name)
        })
    {
        return vec![];
    }
    match entry.path.last() {
        Some(last) if last.identity != entry.snapshot.identity => return vec![],
        None if !entry.snapshot.directory || entry.snapshot.identity != root.identity => {
            return vec![];
        }
        _ => {}
    }
    if let Some(private) = &root.private_control {
        if entry.snapshot.identity == private.identity
            || entry
                .path
                .iter()
                .any(|part| part.identity == private.identity)
        {
            return vec![];
        }
        if let Some(first) = entry.path.first()
            && !matches!(
                yichen_file_native::equivalent_existing_names(&first.name, &private.name_utf16),
                Ok(false)
            )
        {
            return vec![];
        }
    }
    let mut supported = Vec::new();
    if entry.snapshot.directory {
        supported.extend([ServerFileAction::CreateFile, ServerFileAction::Mkdir]);
    }
    if !entry.path.is_empty() {
        let private_ready = root.private_control.as_ref().is_some_and(|private| {
            same_profile(root.identity, private.identity)
                && private.identity != root.identity
                && String::from_utf16(&private.name_utf16)
                    .is_ok_and(|name| yichen_file_native::validate_new_name(&name).is_ok())
        });
        if private_ready {
            supported.push(ServerFileAction::Delete);
        }
        // Cross-volume Move uses the same member actor and checks MoveRename
        // at both ends. Native/profile qualification still precedes acceptance.
        if !entry.snapshot.directory || actor.is_local_owner() {
            supported.push(ServerFileAction::MoveRename);
        }
    }
    supported
}

fn same_profile(root: StoredIdentity, other: StoredIdentity) -> bool {
    root.scheme() == other.scheme() && root.volume() == other.volume()
}

fn public_component(name: &[u16]) -> bool {
    !name.is_empty()
        && name != [u16::from(b'.')]
        && name != [u16::from(b'.'), u16::from(b'.')]
        && !name.iter().any(|unit| matches!(*unit, 0 | 47 | 58 | 92))
}

#[cfg(test)]
mod tests {
    use super::super::BoundComponent;
    use super::*;
    use crate::{PrivateControlBinding, RootSourceKind, StoredSnapshot};
    use std::collections::BTreeMap;

    fn identity(file_id: u8) -> StoredIdentity {
        StoredIdentity::WindowsFileId128 {
            volume: 1,
            file_id: [file_id; 16],
        }
    }
    fn member() -> TrustedFileActor {
        TrustedFileActor::ServerMember {
            workspace_id: "workspace".into(),
            session_id: "session".into(),
            member_id: "member".into(),
            device_id: "device".into(),
            connection_epoch: 1,
        }
    }
    fn root() -> RootBinding {
        RootBinding {
            root_id: "root".into(),
            label: "local".into(),
            host_path_utf16: vec![],
            trusted_source_utf16: vec![],
            network: false,
            identity: identity(1),
            security_generation: 1,
            definition_version: 1,
            published: false,
            shared_display_name: None,
            publication_epoch: 0,
            pending_publication: None,
            private_control: Some(PrivateControlBinding {
                name_utf16: ".yichen-private".encode_utf16().collect(),
                identity: identity(2),
            }),
            continuity: None,
            identity_quarantine: None,
            source_kind: RootSourceKind::MappedDrive,
        }
    }
    fn entry(directory: bool, root_entry: bool) -> BoundEntry {
        let id = identity(if root_entry { 1 } else { 3 });
        BoundEntry {
            root_id: "root".into(),
            generation: 1,
            path: if root_entry {
                vec![]
            } else {
                vec![BoundComponent {
                    name: "entry".encode_utf16().collect(),
                    identity: id,
                    creation_time: Some(1),
                }]
            },
            snapshot: StoredSnapshot {
                identity: id,
                directory,
                length: 0,
                creation_time: 1,
                last_write_time: 1,
                change_time: 1,
                attributes: 0,
            },
            directory_bindings: BTreeMap::new(),
            root_publication: None,
        }
    }

    #[test]
    fn member_support_is_entity_specific_and_directory_targets_keep_their_grants_separate() {
        let root = root();
        assert_eq!(
            actions(&member(), &root, &entry(false, false)),
            vec![ServerFileAction::Delete, ServerFileAction::MoveRename]
        );
        assert_eq!(
            actions(&member(), &root, &entry(true, false)),
            vec![
                ServerFileAction::CreateFile,
                ServerFileAction::Mkdir,
                ServerFileAction::Delete
            ]
        );
        assert_eq!(
            actions(&member(), &root, &entry(true, true)),
            vec![ServerFileAction::CreateFile, ServerFileAction::Mkdir]
        );
        let owner = TrustedFileActor::LocalOwner {
            owner_id: "owner".into(),
            personal_workspace_id: "personal".into(),
            device_id: "device".into(),
        };
        assert!(
            actions(&owner, &root, &entry(true, false)).contains(&ServerFileAction::MoveRename)
        );
    }

    #[test]
    fn unavailable_source_profile_or_stale_entity_never_borrows_the_root_mask() {
        let baseline = root();
        let mut network = baseline.clone();
        network.network = true;
        assert!(actions(&member(), &network, &entry(false, false)).is_empty());
        let mut unsupported = baseline.clone();
        unsupported.identity = StoredIdentity::WindowsFileIndex64 {
            volume: 1,
            file_index: 1,
        };
        assert!(actions(&member(), &unsupported, &entry(false, false)).is_empty());
        let mut legacy = baseline.clone();
        legacy.source_kind = RootSourceKind::LegacySubtree;
        assert!(actions(&member(), &legacy, &entry(false, false)).is_empty());
        for change in 0..4 {
            let mut changed = entry(false, false);
            match change {
                0 => changed.generation += 1,
                1 => changed.root_id = "other-root".into(),
                2 => changed.snapshot.identity = identity(4),
                _ => changed.path[0].name = "..".encode_utf16().collect(),
            }
            assert!(actions(&member(), &baseline, &changed).is_empty());
        }
    }

    #[test]
    fn network_id64_mutation_support_requires_qualified_provider_birth_and_same_entity_profile() {
        let id = |index| StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: index };
        let mut root = root();
        root.network = true; root.identity = id(1); root.trusted_source_utf16 = vec![7];
        root.private_control.as_mut().unwrap().identity = id(2);
        root.continuity = Some(crate::RootContinuityEvidence {
            version: 2, scheme: root.identity.scheme_name().into(),
            provider: crate::RootWindowsProvider::WindowsLanmanRedirector { remote_source_utf16: vec![7] },
            filesystem_name_utf16: vec![], volume_serial: 0,
            volume_observation: Some(crate::RootVolumeObservation::Unavailable { windows_error: 50 }),
            directories: vec![crate::StoredDirectoryIdentityProof { identity: id(1), creation_time: 1 }],
            remote_protocol: crate::RootRemoteProtocolObservation::Unavailable { windows_error: 998 }, session_encryption: None,
        });
        let mut file = entry(false, false); file.snapshot.identity = id(3); file.path[0].identity = id(3);
        assert_eq!(actions(&member(), &root, &file), vec![ServerFileAction::Delete, ServerFileAction::MoveRename]);
        root.private_control = None;
        assert_eq!(actions(&member(), &root, &file), vec![ServerFileAction::MoveRename]);
        root.trusted_source_utf16 = vec![9];
        assert!(actions(&member(), &root, &file).is_empty());
    }

    #[test]
    fn delete_requires_the_original_private_control_profile_not_merely_some_field() {
        let mut root = root();
        root.private_control = None;
        assert_eq!(
            actions(&member(), &root, &entry(false, false)),
            vec![ServerFileAction::MoveRename]
        );
        root.private_control = Some(PrivateControlBinding {
            name_utf16: ".yichen-private".encode_utf16().collect(),
            identity: StoredIdentity::WindowsFileId128 {
                volume: 2,
                file_id: [2; 16],
            },
        });
        assert!(
            !actions(&member(), &root, &entry(false, false)).contains(&ServerFileAction::Delete)
        );
        root.private_control.as_mut().unwrap().identity = identity(2);
        root.private_control.as_mut().unwrap().name_utf16 = "invalid/name".encode_utf16().collect();
        assert!(
            !actions(&member(), &root, &entry(false, false)).contains(&ServerFileAction::Delete)
        );
    }

    #[test]
    fn private_control_entities_and_reserved_names_never_publish_mutation_support() {
        let root = root();
        let mut private = entry(true, false);
        private.snapshot.identity = identity(2);
        private.path[0].identity = identity(2);
        assert!(actions(&member(), &root, &private).is_empty());
        let mut replaced_name = entry(true, false);
        replaced_name.path[0].name = ".YICHEN-PRIVATE".encode_utf16().collect();
        assert!(actions(&member(), &root, &replaced_name).is_empty());
    }
}
