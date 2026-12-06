use super::*;
use crate::purge_wire;
use yichen_file_native::{NativePurgeCursor, ObjectSnapshot};

pub(super) fn root_snapshot(record: &Record, name: &[u16], expected: wire::Snapshot) -> Result<Value, NativeError> {
    Ok(Value::Snapshot { snapshot: private(record)?.recycle_purge_snapshot(&wire::os(name), expected.into())?.into() })
}

pub(super) fn open_cursor(store: &CapStore, record: Arc<Record>, slot: crate::caps::Slot, name: &[u16],
    expected: wire::Snapshot, relative: Vec<purge_wire::Entry>) -> Result<Value, NativeError> {
    let relative: Vec<_> = relative.into_iter().map(Into::into).collect();
    let cursor = private(&record)?.open_recycle_purge_cursor(&wire::os(name), expected.into(), &relative)?;
    let root_snapshot = cursor.root_snapshot();
    let directory_snapshot = cursor.directory_snapshot();
    let cap = store.insert(slot, Object::PurgeCursor(cursor), Some(record.clone()), record.root.clone(), record.slow, record.scheme)?;
    Ok(Value::PurgeOpened { cap, scheme: record.scheme.into(), root_snapshot: root_snapshot.into(), directory_snapshot: directory_snapshot.into() })
}

fn cursor(record: &Record) -> Result<&NativePurgeCursor, NativeError> {
    match &record.object { Object::PurgeCursor(cursor) => Ok(cursor), _ => Err(NativeError::AccessDenied) }
}
pub(super) fn next_page(record: &Record, limit: usize) -> Result<Value, NativeError> {
    Ok(Value::PurgePage { page: cursor(record)?.next_page(limit)?.into() })
}
pub(super) fn remove_entry(record: &Record, name: &[u16], expected: wire::Snapshot, relative: Vec<purge_wire::Entry>)
    -> Result<Value, NativeError> {
    let relative: Vec<_> = relative.into_iter().map(Into::into).collect();
    let expected: ObjectSnapshot = expected.into();
    Ok(Value::PurgeRemoved { removal: private(record)?.purge_recycle_entry(&wire::os(name), expected, &relative)?.into() })
}
