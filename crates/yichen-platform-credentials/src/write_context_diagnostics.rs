//! Diagnostic build only. The writer and its owned keyring result are unchanged.

use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use yichen_process_native::{
    OwnThreadContextSample, compare_own_thread_context, sample_own_thread_context,
};

const PREFIX: &str = "YICHEN-F14-CREDENTIAL-CONTEXT ";
static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(1);

// Sampling or reporting cannot bypass the single original write or replace its result.
fn observe_write_with<S, R>(
    mut sample: impl FnMut() -> S,
    write: impl FnOnce() -> R,
    report: impl FnOnce(Option<&S>, Option<&S>, &R),
) -> R {
    let before = catch_unwind(AssertUnwindSafe(&mut sample)).ok();
    let original_result = write();
    let after = catch_unwind(AssertUnwindSafe(&mut sample)).ok();
    let _ = catch_unwind(AssertUnwindSafe(|| {
        report(before.as_ref(), after.as_ref(), &original_result)
    }));
    original_result
}

fn original_result(result: &Result<(), keyring::Error>) -> serde_json::Value {
    let (status, kind, code) = match result {
        Ok(()) => ("ok", "none", None),
        Err(error) => {
            let kind = match error {
                keyring::Error::PlatformFailure(_) => "platform_failure",
                keyring::Error::NoStorageAccess(_) => "no_storage_access",
                keyring::Error::NoEntry => "no_entry",
                keyring::Error::BadEncoding(_) => "bad_encoding",
                keyring::Error::TooLong(_, _) => "too_long",
                keyring::Error::Invalid(_, _) => "invalid",
                keyring::Error::Ambiguous(_) => "ambiguous",
                _ => "other",
            };
            // The keyring Windows adapter already captured GetLastError immediately.
            // Never query thread-local GetLastError after running the sampler.
            let code = match error {
                keyring::Error::PlatformFailure(inner) | keyring::Error::NoStorageAccess(inner) => {
                    inner
                        .downcast_ref::<keyring::windows::Error>()
                        .map(|error| error.0)
                }
                _ => None,
            };
            ("error", kind, code)
        }
    };
    serde_json::json!({ "status": status, "kind": kind, "windows_code": code })
}

fn record(
    sequence: u64,
    started_at_unix_ms: Option<u64>,
    completed_at_unix_ms: Option<u64>,
    before: Option<&OwnThreadContextSample>,
    after: Option<&OwnThreadContextSample>,
    result: &Result<(), keyring::Error>,
) -> serde_json::Value {
    let sample = |value: Option<&OwnThreadContextSample>| match value {
        Some(value) => serde_json::json!({ "status": "known", "value": value }),
        None => serde_json::json!({ "status": "unknown", "error": {
            "api": "sampler", "domain": "validation", "code": null, "issue": "sampler_panicked" } }),
    };
    serde_json::json!({
        "schema_version": 1,
        "stage": "create_write",
        "boundary": "protected_secret_store.store_new.set_secret",
        "sequence": sequence,
        "started_at_unix_ms": started_at_unix_ms,
        "completed_at_unix_ms": completed_at_unix_ms,
        "before": sample(before),
        "after": sample(after),
        "comparison": before.zip(after).map(|(before, after)| compare_own_thread_context(before, after)),
        "original_result": original_result(result),
    })
}

fn now_unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| duration.as_millis().try_into().ok())
}

pub(crate) fn observe_create_write(
    write: impl FnOnce() -> Result<(), keyring::Error>,
) -> Result<(), keyring::Error> {
    let sequence = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let started_at_unix_ms = now_unix_ms();
    observe_write_with(sample_own_thread_context, write, |before, after, result| {
        let value = record(
            sequence,
            started_at_unix_ms,
            now_unix_ms(),
            before,
            after,
            result,
        );
        let _ = writeln!(std::io::stderr().lock(), "{PREFIX}{value}");
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn boundary_samples_synchronously_around_exactly_one_original_write() {
        let step = Cell::new(0);
        let result = observe_write_with(
            || {
                let value = step.get();
                assert!(value == 0 || value == 2);
                step.set(value + 1);
                value
            },
            || {
                assert_eq!(step.get(), 1);
                step.set(2);
                17
            },
            |before, after, result| {
                assert_eq!(step.get(), 3);
                assert_eq!(before, Some(&0));
                assert_eq!(after, Some(&2));
                assert_eq!(*result, 17);
                step.set(4);
            },
        );
        assert_eq!(result, 17);
        assert_eq!(step.get(), 4);
    }

    #[test]
    fn sampling_or_report_failure_cannot_replace_the_owned_original_error() {
        for failing_sample in [0, 1, 2] {
            let calls = Cell::new(0);
            let writes = Cell::new(0);
            let result = observe_write_with(
                || {
                    let call = calls.get();
                    calls.set(call + 1);
                    assert_ne!(call, failing_sample, "fixed sampler failure");
                    call
                },
                || {
                    writes.set(writes.get() + 1);
                    Err::<(), _>(keyring::Error::PlatformFailure(Box::new(
                        keyring::windows::Error(8),
                    )))
                },
                |before, after, original| {
                    assert_eq!(before.is_none(), failing_sample == 0);
                    assert_eq!(after.is_none(), failing_sample == 1);
                    assert_eq!(original_result(original)["windows_code"], 8);
                    if failing_sample == 2 {
                        panic!("fixed reporter failure");
                    }
                },
            );
            assert_eq!(calls.get(), 2);
            assert_eq!(writes.get(), 1);
            assert!(matches!(result, Err(keyring::Error::PlatformFailure(inner))
                if inner.downcast_ref::<keyring::windows::Error>().is_some_and(|error| error.0 == 8)));
        }
    }

    #[test]
    fn success_is_not_turned_into_failure_by_observation() {
        let result = observe_write_with(
            || panic!("fixed sampler failure"),
            || Ok::<(), u32>(()),
            |_, _, _| {},
        );
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn result_logging_never_formats_backend_messages_attributes_or_bytes() {
        let sentinel = "PRIVATE_SECRET_REFERENCE_TARGET_SID_LUID_SENTINEL";
        let failures = [
            keyring::Error::Invalid(sentinel.into(), sentinel.into()),
            keyring::Error::BadEncoding(sentinel.as_bytes().to_vec()),
            keyring::Error::PlatformFailure(Box::new(std::io::Error::other(sentinel))),
        ];
        for failure in failures {
            let result = Err(failure);
            let rendered = record(1, Some(1), Some(2), None, None, &result).to_string();
            assert!(!rendered.contains(sentinel));
            assert_eq!(
                record(1, Some(1), Some(2), None, None, &result)["original_result"]["windows_code"],
                serde_json::Value::Null
            );
            assert!(rendered.contains("sampler_panicked"));
        }
        let error = Err(keyring::Error::PlatformFailure(Box::new(
            keyring::windows::Error(8),
        )));
        assert_eq!(
            record(2, Some(1), Some(2), None, None, &error)["original_result"]["windows_code"],
            8
        );
    }
}
