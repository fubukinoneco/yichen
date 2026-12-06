use super::*;

fn system_ace(kind: u8, flags: u8, mask: u32) -> Vec<u8> {
    let mut ace = vec![kind, flags, 20, 0];
    ace.extend_from_slice(&mask.to_le_bytes());
    ace.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]);
    ace
}

fn concrete(aces: Vec<Vec<u8>>) -> DaclEvidence {
    DaclEvidence::Acl {
        protected: true,
        revision: ACL_REVISION as u8,
        aces,
    }
}

#[test]
fn appcontainer_rx_os_gate_excludes_windows11_server_and_other_versions() {
    for build in [10240, 19045, 21999] {
        assert!(windows10_client(10, 0, build, 1));
    }
    for (major, minor, build, product) in [
        (10, 0, 22000, 1),
        (10, 0, 26100, 1),
        (10, 0, 19045, 2),
        (10, 0, 19045, 3),
        (6, 3, 9600, 1),
        (11, 0, 30000, 1),
    ] {
        assert!(!windows10_client(major, minor, build, product));
    }
}

#[test]
fn appcontainer_rx_scope_uses_actual_install_stage_and_release_slot_names_not_data_substrings() {
    assert!(program_stage_or_slot(Path::new(
        r"I:\owner\Data\legitimate\.yichen-install-stage-42-abc-0"
    )));
    assert!(program_stage_or_slot(
        &PathBuf::from(r"I:\legitimate\Releases").join("a".repeat(64))
    ));
    for path in [
        r"I:\owner\Data",
        r"I:\application",
        r"I:\runtime\webview2",
        r"I:\.yichen-install-stage-not-owned",
        r"I:\.yichen-install-stage-42-xyz-0",
        r"I:\releases\not-a-build",
        r"\\server\share\.yichen-install-stage-42-abc-0",
    ] {
        assert!(!program_stage_or_slot(Path::new(path)), "{path}");
    }
}

#[test]
fn appcontainer_rx_adds_only_the_two_fixed_rx_aces_without_changing_existing_denies() {
    let deny = system_ace(1, 0, FILE_WRITE_DATA);
    let owner = system_ace(0, 0, FILE_ALL_ACCESS);
    let original = concrete(vec![deny.clone(), owner.clone()]);
    for directory in [false, true] {
        let expected = plan_dacl(&original, directory).unwrap();
        let DaclEvidence::Acl {
            protected,
            revision,
            aces,
        } = &expected
        else {
            panic!()
        };
        assert!(*protected);
        assert_eq!(*revision, ACL_REVISION as u8);
        assert_eq!(&aces[..2], &[deny.clone(), owner.clone()]);
        assert_eq!(aces.len(), 4);
        for (ace, sid) in aces[2..].iter().zip(APP_CONTAINER_SIDS) {
            assert_eq!(ace[0], 0);
            assert_eq!(ace[1], if directory { 3 } else { 0 });
            assert_eq!(&ace[8..], &sid);
            let mask = u32::from_le_bytes(ace[4..8].try_into().unwrap());
            assert_eq!(mask, FILE_GENERIC_READ | FILE_GENERIC_EXECUTE);
            assert_eq!(
                mask & (FILE_WRITE_DATA
                    | FILE_APPEND_DATA
                    | FILE_WRITE_EA
                    | FILE_WRITE_ATTRIBUTES
                    | DELETE
                    | WRITE_DAC
                    | WRITE_OWNER),
                0
            );
        }
        assert_eq!(
            plan_dacl(&expected, directory).unwrap(),
            expected,
            "idempotent, no duplicate grants"
        );
        let prepared = PreparedAcl::new(&expected, SE_DACL_PROTECTED).unwrap();
        assert_eq!(
            dacl_evidence(prepared.descriptor.as_ptr()).unwrap().1,
            expected,
            "in-memory descriptor carries the exact expected ACE sequence"
        );
    }
}

#[test]
fn appcontainer_rx_preserves_existing_ace_order_and_rejects_ambiguous_deny_layouts() {
    let deny = system_ace(1, 0, FILE_READ_DATA);
    let allow = system_ace(0, 0, FILE_ALL_ACCESS);
    let inherited = system_ace(0, INHERITED_ACE as u8, FILE_GENERIC_READ);
    let expected = plan_dacl(
        &concrete(vec![deny.clone(), allow.clone(), inherited.clone()]),
        true,
    )
    .unwrap();
    let DaclEvidence::Acl { aces, .. } = expected else {
        panic!()
    };
    assert_eq!(&aces[..2], &[deny.clone(), allow.clone()]);
    assert_eq!(aces.last(), Some(&inherited));
    for aces in [
        vec![allow.clone(), deny.clone()],
        vec![inherited, allow.clone()],
        vec![system_ace(1, INHERITED_ACE as u8, FILE_READ_DATA)],
        vec![system_ace(9, 0, FILE_GENERIC_READ)],
    ] {
        assert!(plan_dacl(&concrete(aces), true).is_err());
    }
    assert!(plan_dacl(&DaclEvidence::Absent, true).is_err());
    assert!(plan_dacl(&DaclEvidence::Null { protected: true }, true).is_err());
}

#[test]
fn appcontainer_rx_descriptor_bound_is_checked_without_any_filesystem_acl_write() {
    let oversized = concrete(vec![system_ace(0, 0, FILE_ALL_ACCESS); 4000]);
    assert_eq!(
        PreparedAcl::new(&oversized, SE_DACL_PROTECTED)
            .err()
            .unwrap()
            .stage,
        "appcontainer_rx_acl_too_large"
    );
}
