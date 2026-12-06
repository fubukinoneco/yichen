use super::*;

fn stats() -> Statistics {
    Statistics {
        token_id: LocalLuid(3_467_890_123, -123_456_789),
        authentication_id: LocalLuid(3_467_890_124, -123_456_788),
        modified_id: LocalLuid(3_467_890_125, -123_456_787),
        token_type: 1,
        impersonation_level: 0,
    }
}

fn token() -> TokenObservation {
    TokenObservation {
        token_type: Field::Known { value: 1 },
        impersonation_level: Field::Known {
            value: "not_applicable",
        },
        restricted: Field::Known { value: false },
        app_container: Field::Known { value: false },
        elevation_type: Field::Known { value: 1 },
        elevated: Field::Known { value: false },
        integrity_rid: Field::Known { value: 8192 },
        session_id: Field::Known { value: 0 },
    }
}

fn sample() -> OwnThreadContextSample {
    let statistics = Ok(stats());
    OwnThreadContextSample {
        process_id: 7,
        entered_thread_id: 17,
        leaving_thread_id: 17,
        same_sampling_thread: true,
        thread_token: ThreadTokenObservation::Absent {
            win32_error: ERROR_NO_TOKEN,
        },
        effective_token_source: EffectiveSource::ProcessNoThreadToken,
        process_token: token(),
        effective_token: token(),
        effective_logon: logon_from_fixed(2, 0, &Field::Known { value: 0 }),
        process_effective: relation(&statistics, &statistics),
        process_statistics: statistics.clone(),
        effective_statistics: statistics,
    }
}

#[test]
fn fixed_and_lsa_prefix_queries_reject_short_success_structures() {
    let expected = size_of::<TOKEN_ELEVATION>();
    assert!(fixed_size_valid(expected as u32, expected));
    for returned in [0, expected as u32 - 1, expected as u32 + 1] {
        assert!(!fixed_size_valid(returned, expected));
    }
    let prefix = offset_of!(SECURITY_LOGON_SESSION_DATA, Session) + size_of::<u32>();
    assert!(!logon_prefix_valid(0));
    assert!(!logon_prefix_valid(prefix as u32 - 1));
    assert!(logon_prefix_valid(prefix as u32));
    let logon = logon_from_fixed(2, 0, &Field::Known { value: 0 });
    assert_eq!(
        logon.session_id.value(),
        Some(&0),
        "session zero is valid, not failure"
    );
    assert_eq!(logon.token_session_matches.value(), Some(&true));
}

#[test]
fn only_no_thread_token_allows_process_fallback() {
    assert!(matches!(
        effective_source(&ThreadTokenObservation::Present),
        EffectiveSource::Thread
    ));
    assert!(matches!(
        effective_source(&ThreadTokenObservation::Absent { win32_error: 1008 }),
        EffectiveSource::ProcessNoThreadToken
    ));
    for code in [5, 1347, 8, 87] {
        let error = ThreadTokenObservation::Unknown {
            error: QueryError::win32("open_thread_token", code),
        };
        assert!(matches!(effective_source(&error), EffectiveSource::Unknown));
        assert!(matches!(
            effective_source(&ThreadTokenObservation::Absent { win32_error: code }),
            EffectiveSource::Unknown
        ));
    }
}

#[test]
fn primary_and_identification_impersonation_are_not_conflated() {
    let mut value = stats();
    assert!(matches!(impersonation_level(&value), Ok("not_applicable")));
    value.token_type = 2;
    for (level, label) in [
        (0, "anonymous"),
        (1, "identification"),
        (2, "impersonation"),
        (3, "delegation"),
    ] {
        value.impersonation_level = level;
        assert!(matches!(impersonation_level(&value), Ok(found) if found == label));
    }
    value.impersonation_level = 4;
    assert!(impersonation_level(&value).is_err());
}

#[test]
fn token_source_id_authentication_or_modified_change_never_signs_stable() {
    let before = sample();
    assert_eq!(
        compare_own_thread_context(&before, &before).token_identity_status,
        "stable"
    );
    for change in 0..4 {
        let mut after = before.clone();
        let mut statistics = stats();
        match change {
            0 => statistics.token_id.0 += 1,
            1 => statistics.authentication_id.0 += 1,
            2 => statistics.modified_id.0 += 1,
            _ => after.effective_token_source = EffectiveSource::Thread,
        }
        after.effective_statistics = Ok(statistics);
        assert_eq!(
            compare_own_thread_context(&before, &after).token_identity_status,
            "changed"
        );
    }
    let mut after = before.clone();
    after.effective_statistics = Err(QueryError::win32("token_statistics", 5));
    assert_eq!(
        compare_own_thread_context(&before, &after).token_identity_status,
        "unknown"
    );
    after.effective_statistics = Ok(stats());
    after.effective_token_source = EffectiveSource::Unknown;
    assert_eq!(
        compare_own_thread_context(&before, &after).token_identity_status,
        "unknown"
    );
}

#[test]
fn mismatched_process_or_thread_cannot_be_called_the_same_boundary() {
    let before = sample();
    for change in 0..3 {
        let mut after = before.clone();
        match change {
            0 => after.entered_thread_id += 1,
            1 => {
                after.leaving_thread_id += 1;
                after.same_sampling_thread = false;
            }
            _ => after.process_id += 1,
        }
        let compared = compare_own_thread_context(&before, &after);
        assert_eq!(compared.token_identity_status, "changed");
        assert!(!compared.same_process || !compared.same_boundary_thread);
    }
}

#[test]
fn integrity_parser_checks_full_sid_range_but_only_returns_the_label_rid() {
    let valid = [1, 1, 0, 0, 0, 0, 0, 16, 0, 32, 0, 0];
    assert!(matches!(integrity_from_bytes(&valid, 0), Ok(8192)));
    assert!(integrity_from_bytes(&valid[..11], 0).is_err());
    assert!(integrity_from_bytes(&valid, usize::MAX).is_err());
    assert!(integrity_from_bytes(&valid, 12).is_err());
    for (index, value) in [(0, 2), (1, 0), (1, 16), (7, 5)] {
        let mut bad = valid;
        bad[index] = value;
        assert!(integrity_from_bytes(&bad, 0).is_err());
    }
}

#[test]
fn observations_serialize_only_allowlisted_values_not_luids_or_sid_material() {
    let value = serde_json::to_value(sample()).expect("serialize fixed observation");
    let rendered = value.to_string();
    for forbidden in [
        "3467890123",
        "3467890124",
        "3467890125",
        "-123456789",
        "-123456788",
        "-123456787",
        "process_statistics",
        "effective_statistics",
        "UserName",
        "Sid",
        "AuthenticationId",
        "TokenId",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "private identifier serialized: {forbidden}"
        );
    }
    assert_eq!(value["effective_logon"]["session_id"]["value"], 0);
    let unknown = LogonObservation::unknown(QueryError {
        api: "lsa_get_logon_session_data",
        domain: "ntstatus",
        code: Some(-1073741790),
        issue: "api_failed",
    });
    let unknown = serde_json::to_value(unknown).expect("serialize fixed unknown");
    assert_eq!(unknown["logon_type"]["status"], "unknown");
    assert_eq!(unknown["logon_type"]["error"]["code"], -1073741790i64);
}
