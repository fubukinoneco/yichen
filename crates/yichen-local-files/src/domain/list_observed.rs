use super::*;
use yichen_file_native::{NativeError, ObjectIdentity, ObjectSnapshot};

const DIRECTORY_ATTRIBUTE: u32 = 0x10;
const REPARSE_ATTRIBUTE: u32 = 0x400;

/// A name-only local/legacy batch needs strict metadata; an observed ID64
/// network batch has its version fields already and must not reopen siblings.
/// Neither branch issues refs before the enclosing page's final checks.
pub(super) fn qualify_batch(
    observed: bool,
    parent: ObjectIdentity,
    batch: &[(OsString, Option<ObjectSnapshot>)],
    metadata: impl FnOnce(&[OsString]) -> Result<Vec<Result<ObjectSnapshot, NativeError>>, NativeError>,
) -> Result<Vec<Option<StoredSnapshot>>, FileError> {
    if observed {
        let volume = match parent {
            ObjectIdentity::WindowsFileIndex64 { volume, file_index } if volume != 0 && file_index != 0 => volume,
            _ => return Err(FileError::Unavailable),
        };
        if batch.len() > yichen_file_native::OBSERVED_LIST_PAGE_LIMIT {
            return Err(FileError::LimitExceeded);
        }
        return batch.iter().map(|(name, snapshot)| {
            let name: Vec<_> = name.encode_wide().collect();
            let snapshot = snapshot.ok_or(FileError::Unavailable)?;
            if name.is_empty() || name.len() > 255 || name == [u16::from(b'.')]
                || name == [u16::from(b'.'), u16::from(b'.')]
                || name.iter().any(|unit| matches!(*unit, 0 | 47 | 58 | 92)) {
                return Err(FileError::Unavailable);
            }
            if !matches!(snapshot.identity,
                ObjectIdentity::WindowsFileIndex64 { volume: child_volume, file_index }
                    if child_volume == volume && file_index != 0)
                || snapshot.creation_time <= 0
                || snapshot.length > i64::MAX as u64
                || snapshot.directory != (snapshot.attributes & DIRECTORY_ATTRIBUTE != 0)
            {
                return Err(FileError::Unavailable);
            }
            // Enumeration never follows reparse points. Preserve the existing
            // absence of operational refs for those entries without opening it.
            Ok((snapshot.attributes & REPARSE_ATTRIBUTE == 0).then(|| snapshot.into()))
        }).collect();
    }
    if batch.iter().any(|(_, snapshot)| snapshot.is_some()) {
        return Err(FileError::Unavailable);
    }
    let names: Vec<_> = batch.iter().map(|(name, _)| name.clone()).collect();
    let qualified = qualify_list_metadata(metadata(&names)?)?;
    if qualified.len() != names.len() {
        return Err(FileError::Unavailable);
    }
    Ok(qualified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn snapshot() -> ObjectSnapshot {
        ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 8 },
            directory: false, length: 19, creation_time: 20, last_write_time: 21,
            change_time: 22, attributes: 0x20,
        }
    }

    #[test]
    fn network_observations_reuse_all_known_fields_with_zero_metadata_batch_calls() {
        let calls = Cell::new(0);
        let page = qualify_batch(true, snapshot().identity, &[("item".into(), Some(snapshot()))], |_| {
            calls.set(calls.get() + 1);
            Err(NativeError::Unavailable)
        }).unwrap();
        assert_eq!(calls.get(), 0);
        assert_eq!(page, vec![Some(snapshot().into())]);
    }

    #[test]
    fn invalid_observation_discards_whole_page_without_metadata_fallback() {
        let mut invalid = snapshot(); invalid.creation_time = 0;
        for last in [None, Some(invalid), Some(ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [1; 16] },
            ..snapshot()
        }), Some(ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileIndex64 { volume: 9, file_index: 8 },
            ..snapshot()
        }), Some(ObjectSnapshot {
            length: u64::MAX,
            ..snapshot()
        })] {
            let calls = Cell::new(0);
            let mut issued = 0;
            let page = qualify_batch(true, snapshot().identity, &[("good".into(), Some(snapshot())), ("bad".into(), last)], |_| {
                calls.set(calls.get() + 1);
                Ok(vec![])
            }).map(|items| { issued += items.len(); });
            assert_eq!(page, Err(FileError::Unavailable));
            assert_eq!(calls.get(), 0);
            assert_eq!(issued, 0);
        }
    }

    #[test]
    fn observed_batch_rejects_malformed_names_wrong_parent_width_and_oversized_pages_without_io() {
        for name in ["", ".", "..", "..\\escape", "a:b", "a/b", "a\0b", &"a".repeat(256)] {
            assert_eq!(qualify_batch(true, snapshot().identity,
                &[("good".into(), Some(snapshot())), (name.into(), Some(snapshot()))], |_| {
                    panic!("a malformed observed page must not fall back to native metadata");
                }), Err(FileError::Unavailable));
        }
        assert_eq!(qualify_batch(true,
            ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [1; 16] },
            &[("item".into(), Some(snapshot()))], |_| panic!("wrong width")), Err(FileError::Unavailable));
        let page = vec![(OsString::from("item"), Some(snapshot())); yichen_file_native::OBSERVED_LIST_PAGE_LIMIT + 1];
        assert_eq!(qualify_batch(true, snapshot().identity, &page, |_| panic!("oversized page")),
            Err(FileError::LimitExceeded));
    }

    #[test]
    fn reparse_observation_has_no_ref_and_does_not_open_or_enumerate_the_target() {
        let mut junction = snapshot();
        junction.directory = true;
        junction.attributes = DIRECTORY_ATTRIBUTE | REPARSE_ATTRIBUTE;
        let page = qualify_batch(true, snapshot().identity, &[("junction".into(), Some(junction))], |_| {
            panic!("observed reparse entry must not be opened");
        }).unwrap();
        assert_eq!(page, vec![None]);
    }

    #[test]
    fn local_name_only_batches_keep_the_existing_metadata_refusal_contract() {
        let calls = Cell::new(0);
        let page = qualify_batch(false, snapshot().identity, &[("good".into(), None), ("unsafe".into(), None)], |names| {
            calls.set(calls.get() + 1);
            assert_eq!(names, &[OsString::from("good"), OsString::from("unsafe")]);
            Ok(vec![Ok(snapshot()), Err(NativeError::UnsafeObject)])
        }).unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(page, vec![Some(snapshot().into()), None]);
        assert_eq!(qualify_batch(false, snapshot().identity, &[("item".into(), None)], |_| Ok(vec![])),
            Err(FileError::Unavailable));
    }
}
