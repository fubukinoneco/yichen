use super::*;

pub(super) const PAGE_LIMIT: usize = crate::OBSERVED_LIST_PAGE_LIMIT;
pub(super) const NAME_LIMIT: usize = 255;

impl NativeDirectory {
    /// Bounded ID64 observations from this directory's enumeration. These are
    /// not held child capabilities: opening an item still proves its safety,
    /// identity, birth and required version on the actual retained handle.
    pub fn list_observed_page(
        &self,
        skip: usize,
        limit: usize,
    ) -> Result<(Vec<NativeEntry>, bool), NativeError> {
        if self.0.scheme != WindowsIdentityScheme::WindowsFileIndex64
            || !matches!(&self.0.provider,
                WindowsSourceProvider::WindowsLanmanRedirector { remote_source }
                    if !remote_source.is_empty())
        {
            return Err(NativeError::UnsupportedIdentityProfile);
        }
        if limit == 0 || limit > PAGE_LIMIT {
            return Err(NativeError::LimitExceeded);
        }
        let (parent, records, more) = self.list_records_with_parent(skip, limit)?;
        Ok((observed_records(parent, records)?, more))
    }
}

fn observed_records(
    parent: ObjectSnapshot,
    records: Vec<DirectoryListingRecord>,
) -> Result<Vec<NativeEntry>, NativeError> {
    let volume = match parent.identity {
        ObjectIdentity::WindowsFileIndex64 { volume, file_index }
            if parent.directory && volume != 0 && file_index != 0 => volume,
        _ => return Err(NativeError::UnsupportedIdentityProfile),
    };
    if records.len() > PAGE_LIMIT {
        return Err(NativeError::LimitExceeded);
    }
    records.into_iter().map(|record| observed_record(volume, record)).collect()
}

fn observed_record(
    volume: u32,
    record: DirectoryListingRecord,
) -> Result<NativeEntry, NativeError> {
    let name = existing_name(&record.name)?;
    if name.len() > NAME_LIMIT {
        return Err(NativeError::LimitExceeded);
    }
    // FileId is a LARGE_INTEGER carrying an unsigned ID's bit pattern. Zero
    // denotes unavailable identity; it must not trigger child metadata probes.
    let file_index = record.file_id as u64;
    if file_index == 0 {
        return Err(NativeError::SourceUnsupported);
    }
    if record.creation_time <= 0 {
        return Err(NativeError::Unavailable);
    }
    let length = u64::try_from(record.length).map_err(|_| NativeError::UnsafeObject)?;
    Ok(NativeEntry {
        name: record.name,
        snapshot: ObjectSnapshot {
            // FileIdBothDirectoryInfo identifies entries in the parent's
            // qualified volume namespace. An actual open must match this typed
            // identity; this is not independent physical-server evidence.
            identity: ObjectIdentity::WindowsFileIndex64 { volume, file_index },
            directory: record.attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            length,
            creation_time: record.creation_time,
            last_write_time: record.last_write_time,
            change_time: record.change_time,
            attributes: record.attributes,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parent() -> ObjectSnapshot {
        ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 8 },
            directory: true, length: 0, creation_time: 10, last_write_time: 11,
            change_time: 12, attributes: FILE_ATTRIBUTE_DIRECTORY,
        }
    }
    fn record(name: &str) -> DirectoryListingRecord {
        DirectoryListingRecord {
            name: name.into(), attributes: FILE_ATTRIBUTE_ARCHIVE, length: 19,
            creation_time: 20, last_write_time: 21, change_time: 22, file_id: -1,
        }
    }

    #[test]
    fn observed_fields_are_enumeration_facts_not_fabricated_handle_metadata() {
        let entry = observed_records(parent(), vec![record("item.bin")]).unwrap().remove(0);
        assert_eq!(entry.snapshot, ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: u64::MAX },
            directory: false, length: 19, creation_time: 20, last_write_time: 21,
            change_time: 22, attributes: FILE_ATTRIBUTE_ARCHIVE,
        });
        let mut junction = record("junction");
        junction.attributes = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        let entry = observed_records(parent(), vec![junction]).unwrap().remove(0);
        assert_eq!(entry.snapshot.attributes & FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_REPARSE_POINT);
        assert!(entry.snapshot.directory);
    }

    #[test]
    fn one_invalid_record_discards_the_complete_page_without_an_issuable_prefix() {
        for (bad, expected) in [
            ({ let mut r = record("zero"); r.file_id = 0; r }, NativeError::SourceUnsupported),
            ({ let mut r = record("birth"); r.creation_time = 0; r }, NativeError::Unavailable),
            ({ let mut r = record("size"); r.length = -1; r }, NativeError::UnsafeObject),
            (record("..\\escape"), NativeError::InvalidName),
            (record("a:b"), NativeError::InvalidName),
            (record("."), NativeError::InvalidName),
            (record(&"a".repeat(NAME_LIMIT + 1)), NativeError::LimitExceeded),
        ] {
            let mut issued = 0;
            let result = observed_records(parent(), vec![record("good"), bad]).map(|entries| {
                issued += entries.len();
            });
            assert_eq!(result, Err(expected));
            assert_eq!(issued, 0);
        }
    }

    #[test]
    fn observations_require_the_fixed_qualified_parent_namespace_and_finite_page() {
        let mut other = parent();
        other.identity = ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [1; 16] };
        assert!(matches!(observed_records(other, vec![record("item")]),
            Err(NativeError::UnsupportedIdentityProfile)));
        other = parent();
        other.directory = false;
        assert!(matches!(observed_records(other, vec![record("item")]),
            Err(NativeError::UnsupportedIdentityProfile)));
        let records = (0..=PAGE_LIMIT).map(|_| record("item")).collect();
        assert!(matches!(observed_records(parent(), records), Err(NativeError::LimitExceeded)));
    }

    #[cfg(feature = "read-diagnostics")]
    #[test]
    fn observation_conversion_performs_no_native_open_snapshot_or_body_read() {
        let (entries, counts) = crate::observe_native_reads(||
            observed_records(parent(), vec![record("one"), record("two")]));
        assert_eq!(entries.unwrap().len(), 2);
        assert_eq!(counts.native_open_requests, 0);
        assert_eq!(counts.snapshot_calls, 0);
        assert_eq!(counts.metadata_api_requests, 0);
        assert_eq!(counts.data_read_requests, 0);
        assert_eq!(counts.enumeration_api_requests, 0);
    }
}
