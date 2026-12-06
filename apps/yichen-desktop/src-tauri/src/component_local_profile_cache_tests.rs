use super::*;

const NOW: u64 = 1_800_000_000_000;

fn leaf(byte: char) -> String {
    format!("local-{}", byte.to_string().repeat(48))
}

fn entity(seed: u8) -> EntityBinding {
    EntityBinding {
        identity: StoredIdentity::Id128 {
            volume: 7,
            file_id: [seed; 16],
        },
        creation_time_100ns: i64::from(seed),
    }
}

fn registration_record() -> RegistrationRecord {
    RegistrationRecord {
        format: REGISTRATION_FORMAT.to_owned(),
        profile_leaf: leaf('a'),
        owner_directory: entity(1),
        managed_directory: entity(2),
        profile_directory: entity(3),
        registered_at_unix_ms: NOW,
    }
}

fn release_record() -> ReleaseRecord {
    ReleaseRecord {
        format: RELEASE_FORMAT.to_owned(),
        profile_leaf: leaf('a'),
        registration_file: entity(4),
        registration_sha256: "e".repeat(64),
        exited_at_unix_ms: NOW + 10,
    }
}

fn expired(release: &ReleaseRecord, now: u64) -> Result<bool, ProfileCacheError> {
    release_expired(
        &registration_record(),
        &entity(4),
        &"e".repeat(64),
        release,
        now,
    )
}

#[test]
fn profile_names_are_exact_native_port_leaves_not_paths_or_aliases() {
    assert!(valid_profile_leaf(&leaf('a')));
    assert!(valid_profile_leaf(&leaf('0')));
    for bad in [
        "local-a".to_owned(),
        leaf('A'),
        leaf('g'),
        format!("../{}", leaf('a')),
        format!("{} ", leaf('a')),
        format!("{}.json", leaf('a')),
        format!("{}:cache", leaf('a')),
        format!("{}\\saved", leaf('a')),
        format!("{}/saved", leaf('a')),
    ] {
        assert!(!valid_profile_leaf(&bad), "{bad}");
    }
    assert!(matches!(
        ProfileCache::open(PathBuf::from("relative")),
        Err(ProfileCacheError::InvalidPath)
    ));
    assert!(matches!(
        ProfileCache::open(std::env::temp_dir().join("..").join("cache")),
        Err(ProfileCacheError::InvalidPath)
    ));
}

#[test]
fn strict_v1_records_reject_unknown_duplicate_oversized_and_wrong_width_json() {
    let record = registration_record();
    let bytes = serde_json::to_vec(&record).unwrap();
    assert_eq!(decode_record::<RegistrationRecord>(&bytes).unwrap(), record);
    let mut value = serde_json::to_value(&record).unwrap();
    value["unknown"] = serde_json::json!(true);
    assert_eq!(
        decode_record::<RegistrationRecord>(&serde_json::to_vec(&value).unwrap()),
        Err(ProfileCacheError::InvalidRecord)
    );
    let duplicate = format!(
        "{{\"format\":\"{REGISTRATION_FORMAT}\",{}",
        std::str::from_utf8(&bytes)
            .unwrap()
            .strip_prefix('{')
            .unwrap()
    );
    assert!(
        serde_json::from_str::<RegistrationRecord>(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
    assert_eq!(
        decode_record::<RegistrationRecord>(&duplicate.into_bytes()),
        Err(ProfileCacheError::InvalidRecord)
    );
    assert_eq!(
        decode_record::<RegistrationRecord>(&vec![b' '; RECORD_BYTE_LIMIT + 1]),
        Err(ProfileCacheError::InvalidRecord)
    );
    assert_eq!(
        decode_record::<RegistrationRecord>(b"{} trailing"),
        Err(ProfileCacheError::InvalidRecord)
    );
    let mut value = serde_json::to_value(&record).unwrap();
    value["profile_directory"]["identity"]["file_id"] = serde_json::json!(vec![1u8; 17]);
    assert_eq!(
        decode_record::<RegistrationRecord>(&serde_json::to_vec(&value).unwrap()),
        Err(ProfileCacheError::InvalidRecord)
    );
    let mut value = serde_json::to_value(release_record()).unwrap();
    value["ended_at"] = serde_json::json!(NOW);
    assert_eq!(
        decode_record::<ReleaseRecord>(&serde_json::to_vec(&value).unwrap()),
        Err(ProfileCacheError::InvalidRecord)
    );
}

#[test]
fn registration_binds_owner_managed_directory_original_leaf_identity_and_creation() {
    let record = registration_record();
    assert_eq!(record.validate(&leaf('a'), &entity(1), &entity(2)), Ok(()));
    assert_eq!(
        record.validate(&leaf('b'), &entity(1), &entity(2)),
        Err(ProfileCacheError::InvalidRecord)
    );
    assert_eq!(
        record.validate(&leaf('a'), &entity(9), &entity(2)),
        Err(ProfileCacheError::InvalidRecord)
    );
    assert_eq!(
        record.validate(&leaf('a'), &entity(1), &entity(9)),
        Err(ProfileCacheError::InvalidRecord)
    );
    let mut wrong_path = record.clone();
    wrong_path.profile_leaf = "../saved-result".to_owned();
    let mut wrong_version = record.clone();
    wrong_version.format.push_str("-future");
    let mut missing_time = record.clone();
    missing_time.registered_at_unix_ms = 0;
    let mut missing_birth = record.clone();
    missing_birth.profile_directory.creation_time_100ns = 0;
    for invalid in [wrong_path, wrong_version, missing_time, missing_birth] {
        assert_eq!(
            invalid.validate(&leaf('a'), &entity(1), &entity(2)),
            Err(ProfileCacheError::InvalidRecord)
        );
    }
    let snapshot = ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileId128 {
            volume: 7,
            file_id: [3; 16],
        },
        directory: true,
        length: 0,
        creation_time: 3,
        last_write_time: 4,
        change_time: 5,
        attributes: 0x10,
    };
    assert_eq!(record.profile_directory.matches(snapshot), Ok(()));
    assert_eq!(
        record.profile_directory.matches(ObjectSnapshot {
            last_write_time: 999,
            change_time: 1_000,
            ..snapshot
        }),
        Ok(())
    );
    for changed in [
        ObjectSnapshot {
            creation_time: 9,
            ..snapshot
        },
        ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileId128 {
                volume: 7,
                file_id: [9; 16],
            },
            ..snapshot
        },
        ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileIndex64 {
                volume: 7,
                file_index: 3,
            },
            ..snapshot
        },
    ] {
        assert_eq!(
            record.profile_directory.matches(changed),
            Err(ProfileCacheError::Native(NativeError::VersionConflict))
        );
    }
    let mut zero = record.clone();
    zero.profile_directory.identity = StoredIdentity::Id128 {
        volume: 7,
        file_id: [0; 16],
    };
    assert_eq!(
        zero.validate(&leaf('a'), &entity(1), &entity(2)),
        Err(ProfileCacheError::InvalidRecord)
    );
    let mut future = record;
    future.format.push_str("-future");
    assert_eq!(
        future.validate(&leaf('a'), &entity(1), &entity(2)),
        Err(ProfileCacheError::InvalidRecord)
    );
}

#[test]
fn only_first_browser_exit_time_starts_the_shared_seven_day_retention() {
    assert_eq!(RETENTION_MS, 7 * 24 * 60 * 60 * 1_000);
    let release = release_record();
    let expiry = release.exited_at_unix_ms + RETENTION_MS;
    assert_eq!(expired(&release, expiry - 1), Ok(false));
    assert_eq!(expired(&release, expiry), Ok(true));
    assert_eq!(
        expired(&release, NOW),
        Err(ProfileCacheError::ClockBackwards)
    );
    let mut backwards = release.clone();
    backwards.exited_at_unix_ms = NOW - 1;
    assert_eq!(
        expired(&backwards, expiry),
        Err(ProfileCacheError::ClockBackwards)
    );
    let mut overflow = release;
    overflow.exited_at_unix_ms = u64::MAX;
    assert_eq!(
        expired(&overflow, u64::MAX),
        Err(ProfileCacheError::InvalidRecord)
    );
}

#[test]
fn copied_release_wrong_file_identity_digest_and_format_do_not_authorize_deletion() {
    let release = release_record();
    let mut wrong_leaf = release.clone();
    wrong_leaf.profile_leaf = leaf('b');
    let mut wrong_file = release.clone();
    wrong_file.registration_file = entity(9);
    let mut wrong_digest = release.clone();
    wrong_digest.registration_sha256 = "d".repeat(64);
    let mut wrong_format = release.clone();
    wrong_format.format = "browser.closed".to_owned();
    let mut missing_exit = release;
    missing_exit.exited_at_unix_ms = 0;
    for invalid in [
        wrong_leaf,
        wrong_file,
        wrong_digest,
        wrong_format,
        missing_exit,
    ] {
        assert_eq!(
            expired(&invalid, NOW + RETENTION_MS + 100),
            Err(ProfileCacheError::InvalidRecord)
        );
    }
}

#[cfg(windows)]
mod native {
    use super::*;

    struct Fixture {
        path: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let name = format!(
                "yichen-profile-cache-fixture-{}",
                crate::ipc::random_hex(12).unwrap()
            );
            let temp = std::env::temp_dir();
            let parent = NativeDirectory::open_trusted(&temp).unwrap();
            drop(parent.create_private_directory(&name).unwrap());
            Self {
                path: temp.join(name),
            }
        }

        fn root(&self) -> PathBuf {
            self.path.join("component-realms")
        }

        fn cache(&self) -> ProfileCache {
            ProfileCache::open(self.root()).unwrap()
        }

        fn create(&self, cache: &ProfileCache, name: &str) -> (PathBuf, ProfileRegistration) {
            let path = cache.new_profile_path(name).unwrap();
            // The fixture substitutes only the original exclusive create success.
            std::fs::create_dir(&path).unwrap();
            let registration = cache.register_created(name, NOW).unwrap();
            (path, registration)
        }

        fn marker(&self, name: &str, suffix: &str) -> PathBuf {
            self.root()
                .join(MANAGED_DIRECTORY)
                .join(format!("{name}{suffix}"))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // Only newly created isolated fixture content is retired. Failure
            // leaves the fixture rather than using a path-recursive fallback.
            let cleanup = || -> Result<(), ProfileCacheError> {
                let parent = NativeDirectory::open_trusted(self.path.parent().unwrap())?;
                let directory = parent.open_directory(self.path.file_name().unwrap())?;
                let private = parent.open_private_directory(
                    self.path.file_name().unwrap(),
                    directory.snapshot()?.identity,
                )?;
                let (names, more) = directory.list_page(0, MANAGED_ENTRY_LIMIT)?;
                if more {
                    return Err(ProfileCacheError::LimitExceeded);
                }
                for name in names {
                    let snapshot = directory.metadata(&name)?;
                    let entries = if snapshot.directory {
                        let mut manifest = PurgeManifest {
                            scanned_entries: 1,
                            ..PurgeManifest::default()
                        };
                        collect_manifest(
                            &private,
                            name.to_str().unwrap(),
                            snapshot,
                            directory.open_directory(&name)?,
                            &mut Vec::new(),
                            &mut manifest,
                        )?;
                        manifest.entries
                    } else {
                        vec![Vec::new()]
                    };
                    for relative in entries {
                        if let NativePurgeRemoval::Refused { reason, .. } =
                            private.purge_recycle_entry(&name, snapshot, &relative)?
                        {
                            return Err(ProfileCacheError::PurgeRefused(reason));
                        }
                    }
                }
                Ok(())
            };
            if let Err(error) = cleanup() {
                eprintln!("isolated profile fixture retained: {error}");
                return;
            }
            if let Err(error) = std::fs::remove_dir(&self.path) {
                eprintln!("empty profile fixture retained: {error}");
            }
        }
    }

    fn disposition(report: &ProfileMaintenance, name: &str) -> ProfileMaintenanceDisposition {
        report
            .entries
            .iter()
            .find(|entry| entry.profile_leaf == name)
            .unwrap()
            .disposition
            .clone()
    }

    #[test]
    fn cache_is_lazy_and_active_guard_is_not_a_view_or_registration_drop() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        assert!(!fixture.root().exists());
        let name = leaf('a');
        let (path, registration) = fixture.create(&cache, &name);
        std::fs::write(path.join("browser-cache"), b"cache").unwrap();
        drop(registration);
        let report = cache.maintain(NOW + 2 * RETENTION_MS).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Active
        );
        assert!(path.join("browser-cache").exists());
        assert!(!fixture.marker(&name, RELEASE_SUFFIX).exists());
    }

    #[test]
    fn abandoning_unknown_exit_drops_native_guard_without_fabricating_release() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let (path, registration) = fixture.create(&cache, &name);
        let moved = fixture.path.join("unconfirmed-profile");
        assert!(std::fs::rename(&path, &moved).is_err());
        let foreign = fixture.cache();
        assert_eq!(
            foreign.abandon_unconfirmed(&registration),
            Err(ProfileCacheError::ForeignRegistration)
        );
        cache.abandon_unconfirmed(&registration).unwrap();
        cache.abandon_unconfirmed(&registration.clone()).unwrap();
        assert!(cache.state.lock().unwrap().active.is_empty());
        assert_eq!(registration.inner.released_at.load(Ordering::Acquire), 0);
        assert!(!fixture.marker(&name, RELEASE_SUFFIX).exists());
        assert_eq!(
            cache.mark_released(&registration, NOW + 10),
            Err(ProfileCacheError::ForeignRegistration)
        );
        std::fs::rename(&path, &moved).unwrap();
        std::fs::rename(&moved, &path).unwrap();
        let report = cache.maintain(NOW + 2 * RETENTION_MS).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Unreleased
        );
        assert!(path.exists());
    }

    #[test]
    fn abandoning_failed_creation_forgets_only_pending_memory_and_preserves_unknown_disk() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let path = cache.new_profile_path(&name).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("unconfirmed-by-create"), b"unknown").unwrap();
        cache.abandon_pending(&name).unwrap();
        cache.abandon_pending(&name).unwrap();
        assert!(cache.state.lock().unwrap().pending.is_empty());
        assert!(matches!(
            cache.register_created(&name, NOW),
            Err(ProfileCacheError::Duplicate)
        ));
        let report = cache.maintain(NOW + 2 * RETENTION_MS).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Unregistered
        );
        assert!(path.join("unconfirmed-by-create").exists());
        assert!(!fixture.marker(&name, REGISTRATION_SUFFIX).exists());
        assert!(!fixture.marker(&name, RELEASE_SUFFIX).exists());
    }

    #[test]
    fn confirmed_release_is_immutable_and_exact_expiry_removes_nested_cache_then_markers() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let (path, registration) = fixture.create(&cache, &name);
        std::fs::create_dir(path.join("Default")).unwrap();
        std::fs::write(path.join("Default").join("cache"), b"cache").unwrap();
        let exit = NOW + 10;
        cache.mark_released(&registration, exit).unwrap();
        cache
            .mark_released(&registration.clone(), exit + RETENTION_MS / 2)
            .unwrap();
        let release: ReleaseRecord =
            decode_record(&std::fs::read(fixture.marker(&name, RELEASE_SUFFIX)).unwrap()).unwrap();
        assert_eq!(release.exited_at_unix_ms, exit);
        let report = cache.maintain(exit + RETENTION_MS - 1).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::NotExpired
        );
        assert!(path.exists());
        let report = cache.maintain(exit + RETENTION_MS).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Removed
        );
        assert_eq!(report.removed_profiles, 1);
        assert_eq!(report.removed_entries, 5);
        assert!(!path.exists());
        assert!(!fixture.marker(&name, REGISTRATION_SUFFIX).exists());
        assert!(!fixture.marker(&name, RELEASE_SUFFIX).exists());
    }

    #[test]
    fn unknown_legacy_unregistered_and_saved_results_are_never_cache_candidates() {
        let fixture = Fixture::new();
        std::fs::create_dir(fixture.root()).unwrap();
        let legacy = fixture.root().join(leaf('a'));
        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("old-browser"), b"unknown").unwrap();
        let saved = fixture.path.join("saved-result.txt");
        std::fs::write(&saved, b"saved business result").unwrap();
        let cache = fixture.cache();
        let name = leaf('b');
        let unknown = cache.new_profile_path(&name).unwrap();
        std::fs::create_dir(&unknown).unwrap();
        std::fs::write(unknown.join("unconfirmed-create"), b"unknown").unwrap();
        let other = fixture.root().join(MANAGED_DIRECTORY).join("not-a-profile");
        std::fs::create_dir(&other).unwrap();
        let report = cache.maintain(NOW + 2 * RETENTION_MS).unwrap();
        assert!(report.unknown_entries > 0);
        assert!(legacy.join("old-browser").exists());
        assert!(unknown.join("unconfirmed-create").exists());
        assert!(other.exists());
        assert_eq!(std::fs::read(saved).unwrap(), b"saved business result");
        drop(cache);
        let reopened = fixture.cache();
        let report = reopened.maintain(NOW + 3 * RETENTION_MS).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Unregistered
        );
        assert!(unknown.exists());
    }

    #[test]
    fn reopening_requires_persisted_original_exit_and_preserves_missing_exit() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let released = leaf('a');
        let (released_path, released_registration) = fixture.create(&cache, &released);
        cache
            .mark_released(&released_registration, NOW + 10)
            .unwrap();
        let unreleased = leaf('b');
        let (unreleased_path, _) = fixture.create(&cache, &unreleased);
        drop(cache);
        let reopened = fixture.cache();
        assert_eq!(
            reopened.mark_released(&released_registration, NOW + 20),
            Err(ProfileCacheError::ForeignRegistration)
        );
        let report = reopened.maintain(NOW + RETENTION_MS + 10).unwrap();
        assert_eq!(
            disposition(&report, &released),
            ProfileMaintenanceDisposition::Removed
        );
        assert_eq!(
            disposition(&report, &unreleased),
            ProfileMaintenanceDisposition::Unreleased
        );
        assert!(!released_path.exists());
        assert!(unreleased_path.exists());
    }

    #[test]
    fn duplicate_creation_and_backwards_exit_do_not_create_or_refresh_release_evidence() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let path = cache.new_profile_path(&name).unwrap();
        assert_eq!(
            cache.new_profile_path(&name),
            Err(ProfileCacheError::Duplicate)
        );
        std::fs::create_dir(&path).unwrap();
        let registration = cache.register_created(&name, NOW).unwrap();
        assert!(matches!(
            cache.register_created(&name, NOW),
            Err(ProfileCacheError::Duplicate)
        ));
        assert_eq!(
            cache.mark_released(&registration, NOW - 1),
            Err(ProfileCacheError::ClockBackwards)
        );
        assert!(!fixture.marker(&name, RELEASE_SUFFIX).exists());
        cache.mark_released(&registration, NOW + 10).unwrap();
        let report = cache.maintain(NOW + 9).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Retained(ProfileCacheError::ClockBackwards)
        );
        assert!(path.exists());
        assert_eq!(
            cache.mark_released(&registration, NOW + 5),
            Err(ProfileCacheError::ClockBackwards)
        );
    }

    #[test]
    fn registration_retry_accepts_only_the_exact_completed_immutable_first_record() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let path = cache.new_profile_path(&name).unwrap();
        std::fs::create_dir(&path).unwrap();
        let expected_file = {
            let mut state = cache.state.lock().unwrap();
            let managed = state.managed(&cache.root).unwrap();
            let directory = managed.directory.open_directory(OsStr::new(&name)).unwrap();
            let record = RegistrationRecord {
                format: REGISTRATION_FORMAT.to_owned(),
                profile_leaf: name.clone(),
                owner_directory: managed.owner_binding.clone(),
                managed_directory: managed.binding.clone(),
                profile_directory: EntityBinding::from_snapshot(directory.snapshot().unwrap())
                    .unwrap(),
                registered_at_unix_ms: NOW,
            };
            write_record(
                &managed.private,
                &format!("{name}{REGISTRATION_SUFFIX}"),
                &record,
            )
            .unwrap()
            .0
        };
        assert_eq!(
            cache.register_created(&name, NOW + 1).unwrap_err(),
            ProfileCacheError::InvalidRecord
        );
        let registration = cache.register_created(&name, NOW).unwrap();
        assert_eq!(
            registration.inner.registration_file,
            EntityBinding::from_snapshot(expected_file).unwrap()
        );
        cache.mark_released(&registration, NOW + 10).unwrap();
        assert_eq!(
            disposition(&cache.maintain(NOW + RETENTION_MS + 10).unwrap(), &name),
            ProfileMaintenanceDisposition::Removed
        );
    }

    #[test]
    fn copied_registration_and_same_path_replacement_are_retained() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let first = leaf('a');
        let (first_path, first_registration) = fixture.create(&cache, &first);
        let copied = leaf('b');
        let (copied_path, copied_registration) = fixture.create(&cache, &copied);
        cache.mark_released(&first_registration, NOW + 10).unwrap();
        cache.mark_released(&copied_registration, NOW + 10).unwrap();
        std::fs::copy(
            fixture.marker(&first, REGISTRATION_SUFFIX),
            fixture.marker(&copied, REGISTRATION_SUFFIX),
        )
        .unwrap();
        let held_original = fixture.path.join("original-profile");
        std::fs::rename(&first_path, &held_original).unwrap();
        std::fs::create_dir(&first_path).unwrap();
        std::fs::write(first_path.join("replacement-data"), b"not registered").unwrap();
        let report = cache.maintain(NOW + RETENTION_MS + 10).unwrap();
        assert_eq!(
            disposition(&report, &first),
            ProfileMaintenanceDisposition::Retained(ProfileCacheError::Native(
                NativeError::VersionConflict
            ))
        );
        assert_eq!(
            disposition(&report, &copied),
            ProfileMaintenanceDisposition::Retained(ProfileCacheError::InvalidRecord)
        );
        assert!(held_original.exists());
        assert!(first_path.join("replacement-data").exists());
        assert!(copied_path.exists());
        assert!(fixture.marker(&first, RELEASE_SUFFIX).exists());
    }

    #[test]
    fn invalid_existing_release_keeps_active_responsibility_and_never_overwrites_evidence() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let (path, registration) = fixture.create(&cache, &name);
        let marker = fixture.marker(&name, RELEASE_SUFFIX);
        std::fs::write(&marker, b"{\"forged\":true}").unwrap();
        assert_eq!(
            cache.mark_released(&registration, NOW + 10),
            Err(ProfileCacheError::InvalidRecord)
        );
        assert_eq!(std::fs::read(marker).unwrap(), b"{\"forged\":true}");
        let report = cache.maintain(NOW + 2 * RETENTION_MS).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Active
        );
        assert!(path.exists());
    }

    #[test]
    fn readonly_and_hardlinked_entries_refuse_preflight_without_touching_external_bytes() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let (path, registration) = fixture.create(&cache, &name);
        let protected = path.join("readonly-cache");
        std::fs::write(&protected, b"cache").unwrap();
        let original_permissions = std::fs::metadata(&protected).unwrap().permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&protected, readonly).unwrap();
        cache.mark_released(&registration, NOW + 10).unwrap();
        let report = cache.maintain(NOW + RETENTION_MS + 10).unwrap();
        std::fs::set_permissions(&protected, original_permissions).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Retained(ProfileCacheError::Native(
                NativeError::UnsafeObject
            ))
        );
        assert!(protected.exists());
        let saved = fixture.path.join("saved-result.txt");
        std::fs::write(&saved, b"saved bytes").unwrap();
        let link = path.join("cache-hardlink");
        std::fs::hard_link(&saved, &link).unwrap();
        let report = cache.maintain(NOW + RETENTION_MS + 10).unwrap();
        assert_eq!(
            disposition(&report, &name),
            ProfileMaintenanceDisposition::Retained(ProfileCacheError::Native(
                NativeError::UnsafeObject
            ))
        );
        assert_eq!(std::fs::read(&saved).unwrap(), b"saved bytes");
        assert!(link.exists());
        std::fs::remove_file(link).unwrap();
    }

    #[test]
    fn bounded_partial_purge_keeps_both_markers_until_kernel_empty_root_removal() {
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let (path, registration) = fixture.create(&cache, &name);
        for index in 0..REMOVAL_LIMIT + 4 {
            std::fs::write(path.join(format!("cache-{index:04}")), b"").unwrap();
        }
        cache.mark_released(&registration, NOW + 10).unwrap();
        let first = cache.maintain(NOW + RETENTION_MS + 10).unwrap();
        assert_eq!(first.removed_entries, REMOVAL_LIMIT);
        assert_eq!(first.removed_profiles, 0);
        assert_eq!(
            disposition(&first, &name),
            ProfileMaintenanceDisposition::Deferred
        );
        assert!(path.exists());
        assert!(fixture.marker(&name, REGISTRATION_SUFFIX).exists());
        assert!(fixture.marker(&name, RELEASE_SUFFIX).exists());
        let second = cache.maintain(NOW + RETENTION_MS + 10).unwrap();
        assert_eq!(
            disposition(&second, &name),
            ProfileMaintenanceDisposition::Removed
        );
        assert!(!path.exists());
    }

    #[test]
    fn manifest_memory_and_depth_limits_fail_before_purge() {
        let mut full = PurgeManifest {
            entries: vec![Vec::new(); MANIFEST_ENTRY_LIMIT],
            ..PurgeManifest::default()
        };
        assert_eq!(
            push_manifest(&[], &mut full),
            Err(ProfileCacheError::LimitExceeded)
        );
        let snapshot = ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileId128 {
                volume: 7,
                file_id: [3; 16],
            },
            directory: true,
            length: 0,
            creation_time: 3,
            last_write_time: 4,
            change_time: 5,
            attributes: 0x10,
        };
        let entry = NativePurgeEntry {
            name: OsString::from("child"),
            snapshot,
            reparse_tag: 0,
        };
        for attributes in [0x11, 0x410, 0x1010, 0x40010, 0x400010] {
            assert_eq!(
                ordinary_snapshot(
                    ObjectSnapshot {
                        attributes,
                        ..snapshot
                    },
                    true
                ),
                Err(ProfileCacheError::Native(NativeError::UnsafeObject))
            );
        }
        let mut bytes = PurgeManifest {
            name_bytes: MANIFEST_NAME_BYTE_LIMIT,
            ..PurgeManifest::default()
        };
        assert_eq!(
            push_manifest(std::slice::from_ref(&entry), &mut bytes),
            Err(ProfileCacheError::LimitExceeded)
        );
        let fixture = Fixture::new();
        let cache = fixture.cache();
        let name = leaf('a');
        let (path, registration) = fixture.create(&cache, &name);
        cache.mark_released(&registration, NOW + 10).unwrap();
        std::fs::write(path.join("unscanned-cache"), b"cache").unwrap();
        let mut state = cache.state.lock().unwrap();
        let managed = state.managed(&cache.root).unwrap();
        let directory = managed.directory.open_directory(OsStr::new(&name)).unwrap();
        let root = directory.snapshot().unwrap();
        let mut relative = vec![entry; MANIFEST_DEPTH_LIMIT + 1];
        assert_eq!(
            collect_manifest(
                &managed.private,
                &name,
                root,
                directory,
                &mut relative,
                &mut PurgeManifest::default()
            ),
            Err(ProfileCacheError::LimitExceeded)
        );
        let mut one_entry = PurgeManifest {
            scanned_entries: 1,
            entry_limit: 1,
            ..PurgeManifest::default()
        };
        let directory = managed.directory.open_directory(OsStr::new(&name)).unwrap();
        let root = directory.snapshot().unwrap();
        assert_eq!(
            collect_manifest(
                &managed.private,
                &name,
                root,
                directory,
                &mut Vec::new(),
                &mut one_entry
            ),
            Err(ProfileCacheError::LimitExceeded)
        );
        assert_eq!(one_entry.scanned_entries, 2);
        assert!(one_entry.entries.is_empty());
        assert!(path.join("unscanned-cache").exists());
        assert!(path.exists());
        assert!(fixture.marker(&name, REGISTRATION_SUFFIX).exists());
    }
}

#[cfg(windows)]
#[path = "component_local_profile_cache_browser_tests.rs"]
mod browser_tests;
