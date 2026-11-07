use crate::wire::{Identity, Snapshot, os, wide};
use serde::{Deserialize, Serialize};
use yichen_file_native::{NativeEntry, NativeError, OBSERVED_LIST_PAGE_LIMIT};

const NAME_LIMIT: usize = 255;
const DIRECTORY_ATTRIBUTE: u32 = 0x10;

/// Enumeration observations have no child capability, link-count proof or
/// delete-pending proof. They must never replace an actual effect/read open.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    name: Vec<u16>,
    snapshot: Snapshot,
}

impl Entry {
    fn valid(&self, display: bool) -> bool {
        !self.name.is_empty()
            && self.name.len() <= NAME_LIMIT
            && self.name.as_slice() != [b'.' as u16]
            && self.name.as_slice() != [b'.' as u16, b'.' as u16]
            && !self.name.iter().any(|c| matches!(*c, 0 | 47 | 58 | 92))
            && (if display { matches!(self.snapshot.identity,
                Identity::Id128 { volume, file_id } if volume != 0 && file_id != [0; 16]) }
                else { matches!(self.snapshot.identity,
                    Identity::Index64 { volume, file_index } if volume != 0 && file_index != 0) })
            && self.snapshot.creation_time > 0
            && self.snapshot.length <= i64::MAX as u64
            && self.snapshot.directory == (self.snapshot.attributes & DIRECTORY_ATTRIBUTE != 0)
    }
}

pub(crate) fn encode_entries(entries: Vec<NativeEntry>) -> Result<Vec<Entry>, NativeError> {
    let entries: Vec<_> = entries.into_iter().map(|entry| Entry {
        name: wide(&entry.name), snapshot: entry.snapshot.into(),
    }).collect();
    validate_entries(&entries, false)?;
    Ok(entries)
}

pub(crate) fn decode_entries(entries: Vec<Entry>) -> Result<Vec<NativeEntry>, NativeError> {
    validate_entries(&entries, false)?;
    Ok(entries.into_iter().map(|entry| NativeEntry {
        name: os(&entry.name), snapshot: entry.snapshot.into(),
    }).collect())
}

pub(crate) fn encode_display_entries(entries: Vec<NativeEntry>) -> Result<Vec<Entry>, NativeError> {
    let entries: Vec<_> = entries.into_iter().map(|entry| Entry {
        name: wide(&entry.name), snapshot: entry.snapshot.into(),
    }).collect();
    validate_entries(&entries, true)?;
    Ok(entries)
}

pub(crate) fn decode_display_entries(entries: Vec<Entry>) -> Result<Vec<NativeEntry>, NativeError> {
    validate_entries(&entries, true)?;
    Ok(entries.into_iter().map(|entry| NativeEntry {
        name: os(&entry.name), snapshot: entry.snapshot.into(),
    }).collect())
}

fn validate_entries(entries: &[Entry], display: bool) -> Result<(), NativeError> {
    if entries.len() > if display { yichen_file_native::DISPLAY_LIST_PAGE_LIMIT } else { OBSERVED_LIST_PAGE_LIMIT } {
        return Err(NativeError::LimitExceeded);
    }
    if entries.iter().any(|entry| !entry.valid(display)) {
        return Err(NativeError::Unavailable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{binary_io::{Frame, MAX_HEADER, read_frame, write_frame}, protocol::{Header, Value}};

    fn entry() -> Entry {
        Entry {
            name: vec![u16::MAX; NAME_LIMIT],
            snapshot: Snapshot {
                identity: Identity::Index64 { volume: u32::MAX, file_index: u64::MAX },
                directory: false, length: i64::MAX as u64, creation_time: i64::MAX,
                last_write_time: i64::MIN, change_time: i64::MIN,
                attributes: u32::MAX & !DIRECTORY_ATTRIBUTE,
            },
        }
    }

    #[test]
    fn observed_entries_preserve_raw_names_and_all_enumeration_version_fields() {
        let mut honest = entry();
        honest.name = vec![0xd800, u16::from(b'a')];
        let expected = honest.snapshot;
        let entries = decode_entries(encode_entries(vec![NativeEntry {
            name: os(&honest.name), snapshot: expected.into(),
        }]).unwrap()).unwrap();
        assert_eq!(wide(&entries[0].name), honest.name);
        assert_eq!(entries[0].snapshot, expected.into());
    }

    #[test]
    fn observed_page_has_one_finite_width_and_discards_malformed_entries() {
        assert!(decode_entries(vec![entry()]).is_ok());
        let mut bad = entry();
        bad.snapshot.identity = Identity::Id128 { volume: 1, file_id: [1; 16] };
        assert!(matches!(decode_entries(vec![entry(), bad]), Err(NativeError::Unavailable)));
        for name in [vec![], vec![0], vec![47], vec![58], vec![92], vec![46], vec![46, 46],
            vec![97; NAME_LIMIT + 1]] {
            let mut bad = entry(); bad.name = name;
            assert!(matches!(decode_entries(vec![entry(), bad]), Err(NativeError::Unavailable)));
        }
        for identity in [Identity::Index64 { volume: 0, file_index: 1 },
            Identity::Index64 { volume: 1, file_index: 0 }] {
            let mut bad = entry(); bad.snapshot.identity = identity;
            assert!(matches!(decode_entries(vec![entry(), bad]), Err(NativeError::Unavailable)));
        }
        let mut bad = entry(); bad.snapshot.creation_time = 0;
        assert!(matches!(decode_entries(vec![entry(), bad]), Err(NativeError::Unavailable)));
        let mut bad = entry(); bad.snapshot.length = u64::MAX;
        assert!(matches!(decode_entries(vec![entry(), bad]), Err(NativeError::Unavailable)));
        let mut bad = entry(); bad.snapshot.directory = true;
        assert!(matches!(decode_entries(vec![entry(), bad]), Err(NativeError::Unavailable)));
        assert!(matches!(decode_entries(vec![entry(); OBSERVED_LIST_PAGE_LIMIT + 1]),
            Err(NativeError::LimitExceeded)));
    }

    #[test]
    fn maximal_observed_page_fits_the_unchanged_header_bound_and_roundtrips() {
        let header = Header::Reply {
            generation: "g".repeat(64), source: "s".repeat(64), id: u64::MAX,
            result: Ok(Value::ObservedEntries { entries: vec![entry(); OBSERVED_LIST_PAGE_LIMIT], more: true }),
            counts: None,
        };
        let bytes = serde_json::to_vec(&header).unwrap();
        assert!(bytes.len() < MAX_HEADER);
        let mut wire = Vec::new();
        write_frame(&mut wire, &Frame::control(header)).unwrap();
        let frame: Frame<Header> = read_frame(&mut wire.as_slice()).unwrap().unwrap();
        let Header::Reply { result: Ok(Value::ObservedEntries { entries, more }), .. } = frame.header else {
            panic!("unexpected observed page frame");
        };
        assert!(more);
        assert_eq!(decode_entries(entries).unwrap().len(), OBSERVED_LIST_PAGE_LIMIT);
        assert!(frame.bytes.is_empty());
    }

    #[test]
    fn display_page_preserves_id128_and_fits_the_original_wire_budget() {
        let mut row = entry();
        row.snapshot.identity = Identity::Id128 { volume: u64::MAX, file_id: [255; 16] };
        let native = decode_display_entries(vec![row.clone(); yichen_file_native::DISPLAY_LIST_PAGE_LIMIT]).unwrap();
        let header = Header::Reply { generation: "g".repeat(64), source: "s".repeat(64), id: u64::MAX,
            result: Ok(Value::DisplayEntries { entries: encode_display_entries(native).unwrap(), more: true }), counts: None };
        assert!(serde_json::to_vec(&header).unwrap().len() < MAX_HEADER);
        assert!(decode_entries(vec![row.clone()]).is_err(), "ID128 is not an ID64 observation");
        assert!(decode_display_entries(vec![entry()]).is_err(), "display never upgrades an ID64 source");
        assert!(decode_display_entries(vec![row; yichen_file_native::DISPLAY_LIST_PAGE_LIMIT + 1]).is_err());
    }
}
