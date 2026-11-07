use super::{Header, NativeError, ObjectSnapshot, Value};
use yichen_file_native::NewFilePublication;

pub(super) fn reply(header: &Header, expected_stage: ObjectSnapshot) -> Result<NewFilePublication, NativeError> {
    match header {
        Header::Reply { result: Ok(Value::NewFilePublished { snapshot, dacl_sha256, parent_dacl_sha256 }), .. }
            if *dacl_sha256 != [0; 32] && *parent_dacl_sha256 != [0; 32] => {
            let snapshot: ObjectSnapshot = (*snapshot).into();
            if snapshot.identity != expected_stage.identity || snapshot.creation_time != expected_stage.creation_time
                || snapshot.directory || snapshot.length != expected_stage.length || snapshot.attributes != expected_stage.attributes {
                return Err(NativeError::EffectUncertain);
            }
            // The matched worker's native publication checked original-stage
            // CAS and its provider policy. This is the real post-effect version,
            // not a source-read reply that must equal the private-stage version.
            Ok(NewFilePublication { snapshot, dacl_sha256: *dacl_sha256, parent_dacl_sha256: *parent_dacl_sha256 })
        }
        _ => Err(NativeError::EffectUncertain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_file_native::ObjectIdentity;

    fn stages() -> [ObjectSnapshot; 2] {
        [ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 },
            ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] }]
            .map(|identity| ObjectSnapshot { identity, directory: false, length: 18,
                creation_time: 100, last_write_time: 200, change_time: 300, attributes: 32 })
    }

    fn header(snapshot: ObjectSnapshot, dacl_sha256: [u8; 32], parent_dacl_sha256: [u8; 32]) -> Header {
        Header::Reply { generation: "a".repeat(64), source: "b".repeat(64), id: 1, counts: None,
            result: Ok(Value::NewFilePublished { snapshot: snapshot.into(), dacl_sha256, parent_dacl_sha256 }) }
    }

    #[test]
    fn publication_reply_keeps_the_actual_new_version_timestamps() {
        for expected in stages() {
            for changed in [false, true] {
                let mut actual = expected;
                if changed { actual.last_write_time += 1; actual.change_time += 1; }
                let published = reply(&header(actual, [1; 32], [2; 32]), expected).unwrap();
                assert_eq!(published.snapshot, actual);
                assert_eq!(published.dacl_sha256, [1; 32]);
                assert_eq!(published.parent_dacl_sha256, [2; 32]);
            }
        }
    }

    #[test]
    fn publication_reply_rejects_changed_entities_or_missing_security_proof() {
        for expected in stages() {
            for changed in 0..7 {
                let mut actual = expected;
                match changed {
                    0 => actual.identity = match expected.identity {
                        ObjectIdentity::WindowsFileIndex64 { .. } => ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 10 },
                        ObjectIdentity::WindowsFileId128 { .. } => ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [10; 16] },
                    },
                    1 => actual.identity = match expected.identity {
                        ObjectIdentity::WindowsFileIndex64 { file_index, .. } => ObjectIdentity::WindowsFileIndex64 { volume: 8, file_index },
                        ObjectIdentity::WindowsFileId128 { file_id, .. } => ObjectIdentity::WindowsFileId128 { volume: 8, file_id },
                    },
                    2 => actual.identity = match expected.identity {
                        ObjectIdentity::WindowsFileIndex64 { .. } => ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] },
                        ObjectIdentity::WindowsFileId128 { .. } => ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 },
                    },
                    3 => actual.creation_time += 1,
                    4 => actual.directory = true,
                    5 => actual.length += 1,
                    6 => actual.attributes ^= 1,
                    _ => unreachable!(),
                }
                assert_eq!(reply(&header(actual, [1; 32], [2; 32]), expected), Err(NativeError::EffectUncertain));
            }
            for (dacl, parent) in [([0; 32], [2; 32]), ([1; 32], [0; 32])] {
                assert_eq!(reply(&header(expected, dacl, parent), expected), Err(NativeError::EffectUncertain));
            }
            let wrong = Header::Reply { generation: "a".repeat(64), source: "b".repeat(64), id: 1, counts: None,
                result: Ok(Value::Snapshot { snapshot: expected.into() }) };
            assert_eq!(reply(&wrong, expected), Err(NativeError::EffectUncertain));
        }
    }
}
