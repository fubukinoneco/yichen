use std::io::Read;
use std::path::Path;

use yichen_file_native::{NativeDirectory, NativeFile, ObjectSnapshot};

use crate::xingshi_migration_package::PackageBudget;

pub(crate) struct SelectedPackageReader {
    _parent: NativeDirectory,
    file: NativeFile,
    snapshot: ObjectSnapshot,
    offset: u64,
}

impl SelectedPackageReader {
    pub(crate) fn open(selected: &Path, budget: PackageBudget) -> Result<Self, &'static str> {
        let parent = NativeDirectory::open_trusted(selected.parent().ok_or("xingshi.migration.selection_invalid")?)
            .map_err(|_| "xingshi.migration.selection_unavailable")?;
        let file = parent.open_file(selected.file_name().ok_or("xingshi.migration.selection_invalid")?, false)
            .map_err(|_| "xingshi.migration.selection_unavailable")?;
        let snapshot = file.snapshot().map_err(|_| "xingshi.migration.selection_unavailable")?;
        if snapshot.length > budget.archive_bytes.saturating_add(131_072) {
            return Err("xingshi.migration.capture_budget_exceeded");
        }
        Ok(Self { _parent: parent, file, snapshot, offset: 0 })
    }
}

impl Read for SelectedPackageReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = buffer.len().min(65_536).min(self.snapshot.length.saturating_sub(self.offset) as usize);
        if count == 0 { return Ok(0); }
        let bytes = self.file.read_range(self.snapshot, self.offset, count as u32)
            .map_err(|_| std::io::Error::other("selected package changed"))?;
        buffer[..count].copy_from_slice(&bytes);
        self.offset += count as u64;
        Ok(count)
    }
}
