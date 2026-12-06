use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use sha2::{Digest, Sha256};
use yichen_contracts::TransferActor;
use yichen_transfer::core::TransferSource;

use super::consumer::CallBinding;
use super::*;

fn binding() -> CallBinding {
    CallBinding {
        port_id: "original-port".into(),
        source_id: "original-source".into(),
        source_revision: "original-revision".into(),
        identity_epoch: "original-epoch".into(),
        remote_session_id: "a".repeat(32),
        client_session_nonce: "b".repeat(32),
        actor: TransferActor::ServerMember {
            member_id: "c".repeat(32),
            device_id: "original-device".into(),
        },
        component_id: "yichen.entry_wordbook".into(),
        originating_instance_id: "d".repeat(32),
        request_id: "original-call".into(),
        operation_id: "e".repeat(32),
        relative_path: "entry.json".into(),
        kind: UserDataBulkKind::AtomicReplace,
    }
}

fn call() -> CapturedUserDataCall {
    CapturedUserDataCall::synthetic(binding())
}

struct Budget(Arc<AtomicUsize>);
impl Drop for Budget {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn maximum_stage_seals_once_without_copying_or_hashing_the_full_body_again() {
    let bytes = vec![255; USER_DATA_MAX_BYTES];
    let reference = "f".repeat(64);
    let drops = Arc::new(AtomicUsize::new(0));
    let mut stage = OwnedByteStage::new(
        call(),
        reference.clone(),
        bytes.len(),
        Budget(drops.clone()),
    )
    .unwrap();
    let original = call();
    for (index, chunk) in bytes.chunks(USER_DATA_BRIDGE_BYTES).enumerate() {
        let offset = index * USER_DATA_BRIDGE_BYTES;
        assert_eq!(
            stage
                .append(&original, &reference, offset as u32, chunk)
                .unwrap() as usize,
            offset + chunk.len()
        );
        assert_eq!(
            stage
                .append(&original, &reference, offset as u32, chunk)
                .unwrap() as usize,
            offset + chunk.len()
        );
    }
    let first = stage.seal(&original, &reference).unwrap().clone();
    assert_eq!(first.size_bytes as usize, USER_DATA_MAX_BYTES);
    assert_eq!(first.sha256, format!("{:x}", Sha256::digest(&bytes)));
    assert_eq!(&first, stage.seal(&original, &reference).unwrap());
    assert_eq!(
        stage.append(&original, &reference, 0, &[255]),
        Err("component.user_data_stage_sealed")
    );
    let sealed = match stage.into_sealed() {
        Ok(sealed) => sealed,
        Err(_) => panic!("sealed stage"),
    };
    let (mut body, captured, actual, budget) = sealed.into_driver_parts();
    assert_eq!(captured.binding, original.binding);
    assert_eq!(actual, first);
    let snapshot = body.describe().unwrap();
    assert_eq!(snapshot.object.version, actual.sha256);
    assert_eq!(
        body.read_chunk(&snapshot.object, 0, USER_DATA_MAX_BYTES as u32)
            .unwrap(),
        bytes
    );
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(body);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        0,
        "driver still owns original admission"
    );
    drop(budget);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn invalid_local_chunks_and_incomplete_seal_preserve_the_original_stage() {
    let reference = "f".repeat(64);
    let mut stage = OwnedByteStage::new(call(), reference.clone(), 5, ()).unwrap();
    let original = call();
    assert_eq!(
        stage.seal(&original, &reference),
        Err("component.user_data_stage_incomplete")
    );
    assert_eq!(
        stage.append(&original, &reference, 1, b"input"),
        Err("component.user_data_stage_chunk_invalid")
    );
    assert_eq!(
        stage.append(&original, &reference, 0, &[]),
        Err("component.user_data_stage_chunk_invalid")
    );
    assert_eq!(stage.append(&original, &reference, 0, b"in").unwrap(), 2);
    assert_eq!(
        stage.append(&original, &reference, 0, b"no"),
        Err("remote.idempotency_conflict")
    );
    assert_eq!(stage.append(&original, &reference, 2, b"put").unwrap(), 5);
    assert!(stage.seal(&original, &reference).is_ok());
    let oversized_chunk = vec![0; USER_DATA_BRIDGE_BYTES + 1];
    let mut other =
        OwnedByteStage::new(call(), reference.clone(), USER_DATA_MAX_BYTES, ()).unwrap();
    assert_eq!(
        other.append(&original, &reference, 0, &oversized_chunk),
        Err("component.user_data_stage_chunk_invalid")
    );
    assert!(matches!(
        OwnedByteStage::new(call(), reference, USER_DATA_MAX_BYTES + 1, ()),
        Err("component.user_data_file_too_large")
    ));
}

#[test]
fn original_port_source_member_session_component_path_and_operation_cannot_rebind_a_stage() {
    let original = call();
    let reference = "f".repeat(64);
    let mut stage = OwnedByteStage::new(call(), reference.clone(), 5, ()).unwrap();
    for field in 0..11 {
        let mut changed = binding();
        match field {
            0 => changed.port_id = "new-port".into(),
            1 => changed.source_id = "new-source".into(),
            2 => changed.source_revision = "new-revision".into(),
            3 => changed.identity_epoch = "new-epoch".into(),
            4 => changed.remote_session_id = "1".repeat(32),
            5 => changed.client_session_nonce = "2".repeat(32),
            6 => {
                changed.actor = TransferActor::ServerMember {
                    member_id: "3".repeat(32),
                    device_id: "original-device".into(),
                }
            }
            7 => changed.component_id = "yichen.other".into(),
            8 => changed.originating_instance_id = "4".repeat(32),
            9 => changed.relative_path = "other.json".into(),
            10 => changed.operation_id = "5".repeat(32),
            _ => unreachable!(),
        }
        assert_eq!(
            stage.append(
                &CapturedUserDataCall::synthetic(changed),
                &reference,
                0,
                b"input"
            ),
            Err("component.user_data_stage_invalid")
        );
    }
    assert_eq!(
        stage.append(&original, &"6".repeat(64), 0, b"input"),
        Err("component.user_data_stage_invalid")
    );
    assert_eq!(stage.append(&original, &reference, 0, b"input").unwrap(), 5);
    assert!(stage.seal(&original, &reference).is_ok());
}

#[test]
fn empty_stage_has_a_real_empty_seal_and_unsealed_ownership_is_not_consumed() {
    let reference = "f".repeat(64);
    let original = call();
    let stage = OwnedByteStage::new(call(), reference.clone(), 0, ()).unwrap();
    let mut stage = match stage.into_sealed() {
        Err(stage) => stage,
        Ok(_) => panic!("not sealed"),
    };
    let sealed = stage.seal(&original, &reference).unwrap();
    assert_eq!(sealed.size_bytes, 0);
    assert_eq!(sealed.sha256, format!("{:x}", Sha256::digest([])));
    let sealed = match stage.into_sealed() {
        Ok(value) => value,
        Err(_) => panic!("sealed"),
    };
    let (body, _, _, _) = sealed.into_driver_parts();
    assert_eq!(body.describe().unwrap().total_bytes, 0);
}

#[test]
fn list_bound_covers_schema_maximum_multibyte_and_json_escape_expansion() {
    for name in [
        "\u{1f600}".repeat(128),
        "\u{0001}".repeat(128),
        "\\".repeat(128),
        "\"".repeat(128),
    ] {
        assert_eq!(name.chars().count(), 128);
        let entry = serde_json::json!({"name":name,"kind":"file","size_bytes":USER_DATA_MAX_BYTES});
        let listing = serde_json::json!({"entries":vec![entry;4096]});
        let encoded = serde_json::to_vec(&listing).unwrap();
        assert!(encoded.len() <= USER_DATA_LIST_MAX_BYTES);
        assert!(encoded.len() > 176 * 1024);
    }
}
