use crate::{caps::{CapStore, Object}, protocol::{Cap, Command, ViewKey}, wire::{Root, Scheme}};
use yichen_file_native::{NativeDirectory, NativeError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectoryPurpose {
    Strict,
    BrowseRead,
    MemberNames,
    NotDirectory,
}

fn browse_read_command(command: &Command) -> bool {
    matches!(command,
        Command::Snapshot { .. }
        | Command::Continuity { .. }
        | Command::List { .. }
        | Command::ListObserved { .. }
        | Command::OpenDisplayCursor { .. }
        | Command::NextDisplayPage { .. }
        | Command::CaptureMemberNames { .. }
        | Command::ReadMemberNames { .. }
        | Command::Metadata { .. }
        | Command::OpenDirectory { .. }
    ) || {
        #[cfg(feature = "worker-proof")]
        { matches!(command, Command::ProofReadDelay { .. }) }
        #[cfg(not(feature = "worker-proof"))]
        { false }
    }
}

fn assert_cap_access_with(
    command: &Command,
    view: Option<&ViewKey>,
    mut purpose: impl FnMut(&Cap) -> Result<DirectoryPurpose, NativeError>,
) -> Result<(), NativeError> {
    for cap in command.primary().into_iter().chain(command.secondary()).chain(command.tertiary()) {
        match purpose(cap)? {
            DirectoryPurpose::BrowseRead if !browse_read_command(command) => return Err(NativeError::AccessDenied),
            DirectoryPurpose::MemberNames if !matches!(command, Command::ReadMemberNames { .. }) =>
                return Err(NativeError::AccessDenied),
            // A wrapper cannot turn an existing strict parent into a retained
            // display chain. Viewed roots are created in their final purpose.
            DirectoryPurpose::Strict if view.is_some() && matches!(command, Command::OpenDirectory { .. }
                | Command::OpenDisplayCursor { .. }) =>
                return Err(NativeError::AccessDenied),
            _ => {}
        }
    }
    Ok(())
}

/// Check every source/target cap before reserve or any native operation. A
/// caller removing Request.view does not upgrade the immutable native purpose.
pub(crate) fn assert_command_access(
    store: &CapStore,
    command: &Command,
    view: Option<&ViewKey>,
) -> Result<(), NativeError> {
    assert_cap_access_with(command, view, |cap| {
        let record = store.get(cap)?;
        Ok(match &record.object {
            Object::Directory(directory) if directory.is_browse_read_only() => DirectoryPurpose::BrowseRead,
            Object::Directory(_) => DirectoryPurpose::Strict,
            Object::DisplayCursor(_) => DirectoryPurpose::BrowseRead,
            Object::MemberNameSnapshot { .. } => DirectoryPurpose::MemberNames,
            _ => DirectoryPurpose::NotDirectory,
        })
    })?;
    assert_display_view(command, view)?;
    Ok(())
}

fn assert_display_view(command: &Command, view: Option<&ViewKey>) -> Result<(), NativeError> {
    if matches!(command, Command::OpenDisplayCursor { .. } | Command::NextDisplayPage { .. }
        | Command::CaptureMemberNames { .. } | Command::ReadMemberNames { .. })
        && view.is_none() { return Err(NativeError::AccessDenied); }
    Ok(())
}

/// Existing Request.view chooses a downgrade at initial creation, not a new
/// protocol cap kind. The next semantic ABI must stage host and worker together.
pub(crate) fn open_requested_root(
    root: Root,
    expected: Option<Scheme>,
    view: Option<&ViewKey>,
) -> Result<NativeDirectory, NativeError> {
    let root = root.into();
    let expected = expected.map(Into::into);
    if view.is_some() {
        NativeDirectory::open_browse_connected_with_scheme(&root, expected)
    } else {
        NativeDirectory::open_connected_with_scheme(&root, expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Kind;

    fn cap(id: u64, kind: Kind) -> Cap {
        Cap { generation: "1".repeat(64), source: "2".repeat(64), root: "3".repeat(64), id, kind }
    }
    fn snapshot() -> crate::wire::Snapshot {
        yichen_file_native::ObjectSnapshot {
            identity: yichen_file_native::ObjectIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
            directory: true, length: 0, creation_time: 1, last_write_time: 1, change_time: 1, attributes: 0x10,
        }.into()
    }

    #[test]
    fn display_cursor_is_view_bound_readonly_and_never_retains_a_strict_directory() {
        let view = ViewKey { id: 1, epoch: 1 };
        let open = Command::OpenDisplayCursor { cap: cap(1, Kind::Directory) };
        let next = Command::NextDisplayPage { cap: cap(2, Kind::DisplayCursor), limit: 64 };
        assert!(open.allocates() && !next.allocates());
        for command in [&open, &next] {
            assert!(!command.effect());
            assert_eq!(assert_display_view(command, None), Err(NativeError::AccessDenied));
            assert_eq!(assert_display_view(command, Some(&view)), Ok(()));
            assert_eq!(assert_cap_access_with(command, Some(&view), |_| Ok(DirectoryPurpose::BrowseRead)), Ok(()));
        }
        assert_eq!(assert_cap_access_with(&open, Some(&view), |_| Ok(DirectoryPurpose::Strict)), Err(NativeError::AccessDenied));
    }

    #[test]
    fn browse_read_caps_allow_only_display_commands_even_without_a_view_marker() {
        let directory = cap(1, Kind::Directory);
        let commands = [
            Command::Snapshot { cap: directory.clone() },
            Command::Continuity { cap: directory.clone() },
            Command::List { cap: directory.clone(), skip: 0, limit: 16 },
            Command::ListObserved { cap: directory.clone(), skip: 0, limit: 16 },
            Command::Metadata { cap: directory.clone(), names: vec![vec![b'a' as u16]] },
            Command::OpenDirectory { cap: directory.clone(), name: vec![b'a' as u16] },
        ];
        for command in commands {
            assert_eq!(assert_cap_access_with(&command, None, |_| Ok(DirectoryPurpose::BrowseRead)), Ok(()));
            assert!(!command.effect());
            assert_eq!(command.primary().map(|cap| cap.id), Some(directory.id));
            if matches!(command, Command::ListObserved { .. }) { assert!(!command.allocates()); }
        }
        let denied = [
            Command::CreateFile { cap: directory.clone(), name: "x".into() },
            Command::CreateDirectory { cap: directory.clone(), name: "x".into() },
            Command::CreatePrivate { cap: directory.clone(), name: "x".into() },
            Command::OpenPrivate { cap: directory.clone(), name: vec![b'x' as u16], expected: snapshot().identity },
            Command::OpenFile { cap: directory.clone(), name: vec![b'x' as u16], movable: false },
            Command::OpenFile { cap: directory.clone(), name: vec![b'x' as u16], movable: true },
            Command::RenameDirectory { cap: directory.clone(), name: vec![b'x' as u16], expected: snapshot(), new_name: "y".into() },
            Command::MoveDirectory { cap: directory.clone(), parent: cap(2, Kind::Directory),
                name: vec![b'x' as u16], expected: snapshot(), new_name: "y".into() },
        ];
        for command in denied {
            assert_eq!(assert_cap_access_with(&command, None, |_| Ok(DirectoryPurpose::BrowseRead)), Err(NativeError::AccessDenied));
        }
    }

    #[test]
    fn write_source_and_destination_caps_are_both_checked() {
        let command = Command::MoveDirectory { cap: cap(1, Kind::Directory), parent: cap(2, Kind::Directory),
            name: vec![b'x' as u16], expected: snapshot(), new_name: "y".into() };
        for read_only_id in [1, 2] {
            assert_eq!(assert_cap_access_with(&command, None, |cap| Ok(if cap.id == read_only_id {
                DirectoryPurpose::BrowseRead
            } else { DirectoryPurpose::Strict })), Err(NativeError::AccessDenied));
        }
        let command = Command::BeginOverwrite {
            cap: cap(1, Kind::PrivateDirectory), parent: cap(2, Kind::Directory), stage: cap(3, Kind::File),
            name: vec![b'x' as u16], expected: snapshot(), expected_original: [1; 32],
            expected_stage: snapshot(), expected_new: [2; 32], backup_name: "backup".into(), max_backup_bytes: 16,
        };
        let mut inspected = Vec::new();
        assert_eq!(assert_cap_access_with(&command, None, |cap| {
            inspected.push(cap.id);
            Ok(DirectoryPurpose::NotDirectory)
        }), Ok(()));
        assert_eq!(inspected, vec![1, 2, 3]);
        assert_eq!(assert_cap_access_with(&command, None, |cap| Ok(if cap.id == 2 {
            DirectoryPurpose::BrowseRead
        } else { DirectoryPurpose::NotDirectory })), Err(NativeError::AccessDenied));
    }

    #[test]
    fn viewed_open_cannot_retain_a_strict_parent_or_promote_a_read_parent() {
        let view = ViewKey { id: 1, epoch: 1 };
        let command = Command::OpenDirectory { cap: cap(1, Kind::Directory), name: vec![b'x' as u16] };
        assert_eq!(assert_cap_access_with(&command, Some(&view), |_| Ok(DirectoryPurpose::Strict)), Err(NativeError::AccessDenied));
        assert_eq!(assert_cap_access_with(&command, Some(&view), |_| Ok(DirectoryPurpose::BrowseRead)), Ok(()));
        assert_eq!(assert_cap_access_with(&command, None, |_| Ok(DirectoryPurpose::Strict)), Ok(()));
    }
}
