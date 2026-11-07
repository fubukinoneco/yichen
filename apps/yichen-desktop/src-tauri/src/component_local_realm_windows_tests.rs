use super::*;

#[test]
fn release_candidate_remains_retryable_until_the_original_write_succeeds() {
    let mut state = RegistrationState::Pending;
    assert_eq!(state.release_candidate(), None);
    assert!(!state.finished());
    state.accept(7_u64).unwrap();
    assert_eq!(state.release_candidate(), Some(7));
    // A failed external write does not advance this state.
    assert_eq!(state.release_candidate(), Some(7));
    assert!(!state.finished());
    state.released();
    assert!(state.finished());
    assert_eq!(state.release_candidate(), None);
    assert_eq!(state.abandon(), None);
    assert!(matches!(state, RegistrationState::Released));
}

#[test]
fn abandonment_rejects_late_registration_and_never_revives_a_release() {
    let mut pending = RegistrationState::Pending;
    assert_eq!(pending.abandon(), None::<u64>);
    assert!(pending.finished());
    assert_eq!(pending.accept(7), Err(7));
    assert_eq!(pending.release_candidate(), None);

    let mut registered = RegistrationState::Registered(8_u64);
    assert_eq!(registered.abandon(), Some(8));
    registered.released();
    assert!(matches!(registered, RegistrationState::Abandoned));
    assert_eq!(registered.release_candidate(), None);
}

#[test]
fn retirement_uses_the_event_timestamp_and_never_an_expiry_or_poll_timestamp() {
    assert_eq!(
        retirement_action(Some((false, None)), None, Duration::ZERO),
        RetirementAction::Wait
    );
    assert_eq!(
        retirement_action(Some((false, Some(42))), None, Duration::ZERO),
        RetirementAction::Wait
    );
    for elapsed in [Duration::ZERO, PROFILE_OBSERVATION_LIMIT * 2] {
        assert_eq!(
            retirement_action(Some((true, Some(42))), None, elapsed),
            RetirementAction::Release(42)
        );
    }
    for clock in [None, Some(0)] {
        assert_eq!(
            retirement_action(Some((true, clock)), None, Duration::ZERO),
            RetirementAction::Abandon
        );
    }
    assert_eq!(
        retirement_action(Some((false, None)), None, PROFILE_OBSERVATION_LIMIT),
        RetirementAction::Abandon
    );
    assert_eq!(
        retirement_action(None, Some(42), Duration::ZERO),
        RetirementAction::Release(42)
    );
    assert_eq!(
        retirement_action(None, Some(42), PROFILE_OBSERVATION_LIMIT),
        RetirementAction::Abandon
    );
}

fn pending_profile(cache: &Arc<ProfileCache>, index: usize) -> Arc<CreatedProfile> {
    Arc::new(CreatedProfile {
        cache: Arc::clone(cache),
        port: format!("local-{index:048x}"),
        created_at: 1,
        registration: Mutex::new(RegistrationState::Pending),
    })
}

#[test]
fn retired_capacity_and_retry_timeout_abandon_only_memory_without_release() {
    // Configuration and abandon_pending are memory-only: no test profile is created.
    let cache = Arc::new(
        ProfileCache::open(std::env::temp_dir().join("component-profile-host-no-io-test")).unwrap(),
    );
    let now = Instant::now();
    let mut profiles = VecDeque::new();
    let tracked = (0..MAX_RETIRED_PROFILES + 2)
        .map(|index| pending_profile(&cache, index))
        .collect::<Vec<_>>();
    for profile in &tracked {
        let abandoned = enqueue_retired(
            &mut profiles,
            RetiredProfile {
                observation: None,
                profile: Arc::clone(profile),
                exited_at: Some(42),
                phase_started: now,
            },
            now,
        );
        assert!(abandoned.iter().all(|profile| !profile.finished()));
        for profile in abandoned {
            profile.abandon();
        }
    }
    assert_eq!(profiles.len(), MAX_RETIRED_PROFILES);
    assert!(tracked[0].finished());
    assert!(tracked[1].finished());
    assert!(!tracked[2].finished());
    assert!(
        profiles
            .iter()
            .all(|entry| entry.observation.is_none() && entry.exited_at == Some(42))
    );
    let abandoned = refresh_retired(&mut profiles, now + PROFILE_OBSERVATION_LIMIT);
    assert_eq!(abandoned.len(), MAX_RETIRED_PROFILES);
    assert!(profiles.is_empty());
    assert!(abandoned.iter().all(|profile| !profile.finished()));
    for profile in abandoned {
        profile.abandon();
    }
    assert!(tracked.iter().all(|profile| profile.finished()));
    for profile in tracked {
        assert!(matches!(
            *profile.registration.lock().unwrap(),
            RegistrationState::Abandoned
        ));
    }
}
