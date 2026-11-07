use crate::wire::{self, Snapshot};
use serde::{Deserialize, Serialize};
use yichen_file_native::{NativePurgeEntry, NativePurgePage, NativePurgeRefusal, NativePurgeRemoval};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub name: Vec<u16>,
    pub snapshot: Snapshot,
    pub reparse_tag: u32,
}

impl From<&NativePurgeEntry> for Entry {
    fn from(value: &NativePurgeEntry) -> Self {
        Self { name: wire::wide(&value.name), snapshot: value.snapshot.into(), reparse_tag: value.reparse_tag }
    }
}
impl From<Entry> for NativePurgeEntry {
    fn from(value: Entry) -> Self {
        Self { name: wire::os(&value.name), snapshot: value.snapshot.into(), reparse_tag: value.reparse_tag }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    pub entries: Vec<Entry>,
    pub complete: bool,
}
impl From<NativePurgePage> for Page {
    fn from(value: NativePurgePage) -> Self {
        Self { entries: value.entries.iter().map(Into::into).collect(), complete: value.complete }
    }
}
impl From<Page> for NativePurgePage {
    fn from(value: Page) -> Self {
        Self { entries: value.entries.into_iter().map(Into::into).collect(), complete: value.complete }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal { NotEmpty, NotFound, VersionChanged, ReadOnly, AccessDenied, Busy, Unsupported }
impl From<NativePurgeRefusal> for Refusal {
    fn from(value: NativePurgeRefusal) -> Self {
        match value {
            NativePurgeRefusal::NotEmpty => Self::NotEmpty,
            NativePurgeRefusal::NotFound => Self::NotFound,
            NativePurgeRefusal::VersionChanged => Self::VersionChanged,
            NativePurgeRefusal::ReadOnly => Self::ReadOnly,
            NativePurgeRefusal::AccessDenied => Self::AccessDenied,
            NativePurgeRefusal::Busy => Self::Busy,
            NativePurgeRefusal::Unsupported => Self::Unsupported,
        }
    }
}
impl From<Refusal> for NativePurgeRefusal {
    fn from(value: Refusal) -> Self {
        match value {
            Refusal::NotEmpty => Self::NotEmpty,
            Refusal::NotFound => Self::NotFound,
            Refusal::VersionChanged => Self::VersionChanged,
            Refusal::ReadOnly => Self::ReadOnly,
            Refusal::AccessDenied => Self::AccessDenied,
            Refusal::Busy => Self::Busy,
            Refusal::Unsupported => Self::Unsupported,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Removal {
    Removed { remaining_root: Option<Snapshot> },
    Refused { reason: Refusal, remaining_root: Snapshot },
}
impl From<NativePurgeRemoval> for Removal {
    fn from(value: NativePurgeRemoval) -> Self {
        match value {
            NativePurgeRemoval::Removed { remaining_root } => Self::Removed { remaining_root: remaining_root.map(Into::into) },
            NativePurgeRemoval::Refused { reason, remaining_root } => Self::Refused { reason: reason.into(), remaining_root: remaining_root.into() },
        }
    }
}
impl From<Removal> for NativePurgeRemoval {
    fn from(value: Removal) -> Self {
        match value {
            Removal::Removed { remaining_root } => Self::Removed { remaining_root: remaining_root.map(Into::into) },
            Removal::Refused { reason, remaining_root } => Self::Refused { reason: reason.into(), remaining_root: remaining_root.into() },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_file_native::{ObjectIdentity, ObjectSnapshot};
    fn snapshot() -> ObjectSnapshot {
        ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [5; 16] },
            directory: true, length: 0, creation_time: 3, last_write_time: 4, change_time: 5, attributes: 0x10 }
    }
    #[test]
    fn purge_wire_preserves_raw_names_identity_and_finite_results() {
        let entry = NativePurgeEntry { name: wire::os(&[0xd800, 0x20, 0x2e]), snapshot: snapshot(), reparse_tag: 0 };
        let encoded = serde_json::to_vec(&Entry::from(&entry)).unwrap();
        let decoded: Entry = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(NativePurgeEntry::from(decoded), entry);
        for reason in [NativePurgeRefusal::NotEmpty, NativePurgeRefusal::NotFound, NativePurgeRefusal::VersionChanged,
            NativePurgeRefusal::ReadOnly, NativePurgeRefusal::AccessDenied, NativePurgeRefusal::Busy, NativePurgeRefusal::Unsupported] {
            let original = NativePurgeRemoval::Refused { reason, remaining_root: snapshot() };
            let wire = serde_json::to_vec(&Removal::from(original)).unwrap();
            assert_eq!(NativePurgeRemoval::from(serde_json::from_slice::<Removal>(&wire).unwrap()), original);
        }
        let completed = NativePurgeRemoval::Removed { remaining_root: None };
        assert_eq!(NativePurgeRemoval::from(Removal::from(completed)), completed);
        let mut value = serde_json::to_value(Removal::from(completed)).unwrap();
        value["path"] = serde_json::json!("not a capability");
        assert!(serde_json::from_value::<Removal>(value).is_err());
    }
}
