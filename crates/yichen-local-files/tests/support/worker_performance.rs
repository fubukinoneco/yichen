use super::*;
use std::collections::BTreeMap;
use yichen_file_native::{NativeDirectory, NativeReadObservation, observe_native_reads};
use yichen_file_worker::observe_worker_reads;

fn native_counts(c: &NativeReadObservation) -> serde_json::Value {
    serde_json::json!({"opens":c.native_open_requests,"snapshots":c.snapshot_calls,
    "metadata_api_requests":c.metadata_api_requests,"enum_api_requests":c.enumeration_api_requests,"enum_buffer_capacity_bytes":c.enumeration_buffer_capacity_bytes,
    "observed_records_including_offset_rescan":c.observed_directory_records,"data_read_requests":c.data_read_requests,"enumerated_entity_count":c.enumerated_directories.len()})
}
fn domain_counts(c: &LocalFileReadObservation) -> serde_json::Value {
    serde_json::json!({"root_catalog_queries":c.root_catalog_queries,
    "private_reservation_queries":c.private_reservation_queries,"shared_source_queries":c.shared_source_queries,"entry_expiry_sweeps":c.entry_expiry_sweeps,
    "entry_expiry_visits":c.entry_expiry_visits,"entry_leases_issued":c.entry_leases_issued,"cursor_expiry_sweeps":c.cursor_expiry_sweeps,
    "cursor_expiry_visits":c.cursor_expiry_visits})
}
fn add(mut a: NativeReadObservation, b: NativeReadObservation) -> NativeReadObservation {
    a.native_open_requests += b.native_open_requests;
    a.snapshot_calls += b.snapshot_calls;
    a.metadata_api_requests += b.metadata_api_requests;
    a.enumeration_api_requests += b.enumeration_api_requests;
    a.enumeration_buffer_capacity_bytes += b.enumeration_buffer_capacity_bytes;
    a.observed_directory_records += b.observed_directory_records;
    a.data_read_requests += b.data_read_requests;
    for identity in b.enumerated_directories {
        if !a.enumerated_directories.contains(&identity) {
            a.enumerated_directories.push(identity);
        }
    }
    a
}
pub fn samples(
    manager: &LocalFileManager,
    auth: &authorization::RealAuthorization,
    actor: &TrustedFileActor,
    mode: &str,
    path: &std::path::Path,
) -> serde_json::Value {
    let mut scenes = Vec::new();
    let mut tick = 1u64;
    for (name, expected) in [("small", 32), ("large", 544), ("deep", 2)] {
        let native = NativeDirectory::open_trusted(&path.join(name)).unwrap();
        let identity = native.snapshot().unwrap().identity;
        let (floor, more) = native.diagnostic_display_page(0, 4096).unwrap();
        assert!(!more);
        assert_eq!(floor.len(), expected);
        let common_expected: BTreeMap<_, _> = floor
            .iter()
            .map(|r| {
                (
                    r.name.to_string_lossy().into_owned(),
                    (r.directory, (!r.directory).then_some(r.length)),
                )
            })
            .collect();
        let mut samples = Vec::new();
        for repeat in 0..=20 {
            let now = tick * 300_001;
            tick += 1;
            let root = manager.enter_root(actor, "root", now).unwrap();
            let parent = manager
                .list(
                    actor,
                    &LocalFileListRequest {
                        directory_ref: root.entry_ref,
                        cursor: None,
                        page_size: 128,
                    },
                    now,
                )
                .unwrap();
            let directory = parent
                .entries
                .iter()
                .find(|e| e.display_name == name)
                .unwrap();
            let mut cursor = None;
            let mut pages = Vec::new();
            let mut common = BTreeMap::new();
            let all_start = Instant::now();
            loop {
                let request = LocalFileListRequest {
                    directory_ref: directory.entry_ref.clone(),
                    cursor,
                    page_size: 128,
                };
                let captures = auth.captures.load(Ordering::SeqCst);
                let start = Instant::now();
                let (((result, domain), native_trace), worker_trace) = observe_worker_reads(|| {
                    observe_native_reads(|| {
                        observe_local_file_reads(|| manager.list(actor, &request, now))
                    })
                });
                let backend_us = start.elapsed().as_micros();
                let page = result.unwrap();
                let trace = add(native_trace, worker_trace.native);
                assert_eq!(trace.enumerated_directories, vec![identity]);
                assert_eq!(trace.data_read_requests, 0);
                assert_eq!(domain.entry_expiry_sweeps, 1);
                assert_eq!(domain.entry_leases_issued, page.entries.len() as u64);
                assert_eq!(auth.captures.load(Ordering::SeqCst) - captures, 2);
                if mode == "worker" {
                    assert!(
                        worker_trace.ipc_requests < 40,
                        "bounded metadata batch must not issue per-child RPC"
                    );
                }
                let start = Instant::now();
                let encoded = serde_json::to_vec(&page).unwrap();
                let json_us = start.elapsed().as_micros();
                pages.push(serde_json::json!({"entries":page.entries.len(),"backend_us":backend_us,"json_encode_us":json_us,
                    "logical_request_json_bytes":serde_json::to_vec(&request).unwrap().len(),"logical_response_json_bytes":encoded.len(),
                    "native":native_counts(&trace),"domain":domain_counts(&domain),"authorization_snapshot_captures":2,
                    "worker_ipc_requests":worker_trace.ipc_requests,"worker_native_us":worker_trace.native_us}));
                for e in page.entries {
                    common.insert(
                        e.display_name,
                        (e.kind == LocalFileEntryKind::Directory, e.byte_length),
                    );
                }
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
                assert!(pages.len() <= 8);
            }
            assert_eq!(common, common_expected);
            samples.push(serde_json::json!({"repeat":repeat,"state":if repeat==0{"setup-warm"}else{"warm"},
                "first_backend_usable_page_us":pages[0]["backend_us"],"full_backend_plus_json_and_test_aggregation_us":all_start.elapsed().as_micros(),"pages":pages}));
        }
        scenes.push(
            serde_json::json!({"name":name,"entries":expected,"warm_runs":20,"samples":samples}),
        );
    }
    serde_json::json!({"mode":mode,"objects":595,"qualification":"real current A1 member/start+terminal snapshots","scenes":scenes})
}
pub fn assert_equivalent_counts(a: &serde_json::Value, b: &serde_json::Value) {
    for (a, b) in a["scenes"]
        .as_array()
        .unwrap()
        .iter()
        .zip(b["scenes"].as_array().unwrap())
    {
        for (a, b) in a["samples"]
            .as_array()
            .unwrap()
            .iter()
            .zip(b["samples"].as_array().unwrap())
        {
            assert_eq!(
                a["pages"].as_array().unwrap().len(),
                b["pages"].as_array().unwrap().len()
            );
            for (a, b) in a["pages"]
                .as_array()
                .unwrap()
                .iter()
                .zip(b["pages"].as_array().unwrap())
            {
                assert_eq!(a["entries"], b["entries"]);
                assert_eq!(a["native"], b["native"]);
                assert_eq!(
                    a["authorization_snapshot_captures"],
                    b["authorization_snapshot_captures"]
                );
            }
        }
    }
}
