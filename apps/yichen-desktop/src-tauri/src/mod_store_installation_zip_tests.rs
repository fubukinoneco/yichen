use super::*;

#[test]
fn selected_bytes_use_only_contiguous_bounded_standard_file_reads() {
    let original = vec![7_u8; FILE_READ_MAX_BYTES as usize + 3];
    let mut calls = 0;
    let read = read_bounded_zip("file.original", original.len() as u64, COMPONENT_RUNTIME_MAX_ZIP_BYTES as u64, |request| {
        calls += 1;
        assert_eq!(request.reference_id, "file.original");
        assert!(request.max_bytes <= FILE_READ_MAX_BYTES);
        let start = request.offset as usize;
        let end = (start + request.max_bytes as usize).min(original.len());
        Ok(FileReadChunk {
            reference_id: request.reference_id.clone(),
            offset: request.offset,
            bytes: original[start..end].to_vec(),
            end_of_file: end == original.len(),
        })
    })
    .unwrap();
    assert_eq!(read, original);
    assert_eq!(calls, 2);
}

#[test]
fn invalid_sizes_fail_before_any_read_and_changed_or_partial_reads_fail_closed() {
    for size in [0, COMPONENT_RUNTIME_MAX_ZIP_BYTES as u64 + 1] {
        assert!(
            read_bounded_zip("file.original", size, COMPONENT_RUNTIME_MAX_ZIP_BYTES as u64, |_| panic!(
                "invalid size must not read"
            ))
            .is_err()
        );
    }
    for mutation in 0..6 {
        assert!(
            read_bounded_zip("file.original", 3, 3, |request| {
                let mut chunk = FileReadChunk {
                    reference_id: request.reference_id.clone(),
                    offset: request.offset,
                    bytes: vec![1, 2, 3],
                    end_of_file: true,
                };
                match mutation {
                    0 => chunk.reference_id = "file.other".to_owned(),
                    1 => chunk.offset += 1,
                    2 => chunk.bytes.clear(),
                    3 => chunk.bytes.pop().map(|_| ()).unwrap(),
                    4 => chunk.end_of_file = false,
                    5 => chunk.bytes.push(4),
                    _ => unreachable!(),
                }
                Ok(chunk)
            })
            .is_err(),
            "mutation {mutation}"
        );
    }
    assert_eq!(
        read_bounded_zip("file.original", 3, 3, |_| Err("file.original_error")),
        Err("file.original_error")
    );
}

#[test]
fn production_picker_has_no_web_path_input_and_reuses_original_file_capabilities() {
    let source = include_str!("mod_store_installation_zip.rs");
    for required in [
        ".blocking_pick_file()",
        ".handle_register(",
        ".bind_native_selection_epoch(",
        "FileService::new(&registry)",
        ".handle_release(",
        "captured.require_current(app)?",
    ] {
        assert!(
            source.contains(required),
            "missing native file boundary {required}"
        );
    }
    for forbidden in [
        "fs::read",
        "File::open",
        "SYSTEM_FILE_PICKER_SAVE_FILE_COMMAND",
        "Write",
        "reqwest",
    ] {
        assert!(
            !source.contains(forbidden),
            "unexpected alternate filesystem path {forbidden}"
        );
    }
    assert!(source.contains("COMPONENT_RUNTIME_MAX_ZIP_BYTES"));
    assert!(source.contains("FILE_READ_MAX_BYTES"));
}
