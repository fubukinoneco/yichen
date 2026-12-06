use super::*;

pub(super) fn copy_verified_export(host: &NativeApp, operation_id: &str, root: &std::path::Path) -> PathBuf {
    let state = host.app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>();
    let context = state.runtime.context(operation_id).unwrap();
    let draft = context.draft.lock().unwrap();
    let source = draft.as_ref().unwrap().exported.as_ref().unwrap();
    let mut reader = source.clone();
    reader.rewind().unwrap();
    let receipt = context.ledger.export_receipt(operation_id).unwrap().unwrap();
    let mut file = NativeDirectory::open_trusted(root).unwrap().create_file("chosen-synthetic.yxingshi").unwrap();
    let mut buffer = [0u8;65_536];
    let mut offset = 0;
    while offset < receipt.encrypted_bytes {
        let count = (receipt.encrypted_bytes - offset).min(65_536) as usize;
        reader.read_exact(&mut buffer[..count]).unwrap();
        file.write_range(offset, &buffer[..count]).unwrap();
        offset += count as u64;
    }
    file.sync().unwrap();
    assert_eq!(file.snapshot().unwrap().length, receipt.encrypted_bytes);
    root.join("chosen-synthetic.yxingshi")
}
