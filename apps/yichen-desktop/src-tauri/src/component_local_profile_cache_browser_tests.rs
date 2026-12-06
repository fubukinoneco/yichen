//! Opt-in owner/real-realm evidence, not authenticated Desktop installation evidence.

use std::{
    any::Any,
    collections::BTreeMap,
    ffi::OsStr,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tauri::{App, Manager, Window, Wry};
use yichen_component_realm::{
    RealmAssets, RealmCallbacks, RealmLayout, RealmPreparationState, RealmRetirement, WindowsRealm,
};
use yichen_file_native::{
    NativeDirectory, NativeError, NativePrivateControlSecurity, NativePrivateDirectory,
};
use yichen_webview_native::BrowserEnvironmentExitObservation;

use crate::component_local_profile_cache::{
    MANAGED_DIRECTORY, ProfileCache, ProfileMaintenanceDisposition, ProfileRegistration,
    REGISTRATION_SUFFIX, RELEASE_SUFFIX, RegistrationRecord, ReleaseRecord, read_record,
    release_expired,
};

const LABEL_ENV: &str = "YICHEN_U99_BROWSER_TEST_LABEL";
const PROGRAM_ENV: &str = "YICHEN_U99_BROWSER_TEST_PROGRAM_ROOT";
const WINDOW_LABEL: &str = "u99-profile-owner-browser-test";
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const EXIT_TIMEOUT: Duration = Duration::from_secs(20);
const WINDOW_TIMEOUT: Duration = Duration::from_secs(3);
const PUMP_INTERVAL: Duration = Duration::from_millis(10);
const AUTHOR_TEXT: &str = "U99 real browser profile owner";
const AUTHOR_SCRIPT: &str = r#"(() => {
  const root = document.querySelector('#root');
  root.textContent = 'U99 real browser profile owner';
  root.dataset.u99Profile = window.__YICHEN_COMPONENT_BOOTSTRAP__.profileLeaf;
  window.ipc.postMessage(JSON.stringify({
    stage: 'u99-author-ready', profileLeaf: root.dataset.u99Profile,
    text: root.textContent, children: root.childElementCount,
    tauri: typeof window.__TAURI_INTERNALS__
  }));
})();"#;

struct Fixture {
    path: PathBuf,
    private: NativePrivateDirectory,
}

impl Fixture {
    fn create() -> Result<Self, String> {
        let tag = match std::env::var(LABEL_ENV) {
            Ok(tag) => tag,
            Err(std::env::VarError::NotPresent) => "native".to_owned(),
            Err(error) => return Err(format!("invalid fixture label: {error}")),
        };
        require(
            !tag.is_empty()
                && tag.len() <= 20
                && tag
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "fixture label must contain only 1-20 lowercase ASCII letters, digits or hyphens",
        )?;
        let workspace_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .ok_or("workspace parent unavailable")?;
        let workspace = NativeDirectory::open_trusted(workspace_path)
            .map_err(|error| format!("open compiled workspace: {error:?}"))?;
        let validation = match workspace.open_directory(OsStr::new(".validation")) {
            Ok(directory) => directory,
            Err(NativeError::NotFound) => workspace
                .create_directory(".validation")
                .map_err(|error| format!("create validation parent: {error:?}"))?,
            Err(error) => return Err(format!("open validation parent: {error:?}")),
        };
        let name = format!("u99-browser-{tag}-{}", crate::ipc::random_hex(8)?);
        // FILE_CREATE owns only this new leaf. No caller supplies a path or an old fixture.
        let private = validation
            .create_private_directory(&name)
            .map_err(|error| format!("create fresh fixture: {error:?}"))?;
        require(
            private
                .control_security()
                .map_err(|error| format!("fixture security: {error:?}"))?
                == NativePrivateControlSecurity::LocalOwnerOnly,
            "fixture is not local-owner-only",
        )?;
        Ok(Self {
            path: workspace_path.join(".validation").join(name),
            private,
        })
    }

    fn write_new(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let mut file = self
            .private
            .create_staging(name)
            .map_err(|error| format!("create {name}: {error:?}"))?;
        file.write_range(0, bytes)
            .map_err(|error| format!("write {name}: {error:?}"))?;
        require(
            file.snapshot()
                .map_err(|error| format!("snapshot {name}: {error:?}"))?
                .length
                == bytes.len() as u64,
            "fixture evidence write length differs",
        )
    }
}

#[derive(Default)]
struct CallbackEvidence {
    prepared: Vec<String>,
    author_load_started: usize,
    messages: Vec<Value>,
    retired: Vec<String>,
}

impl CallbackEvidence {
    fn author_ready(&self, leaf: &str) -> bool {
        self.messages.iter().any(|message| {
            message["stage"] == "u99-author-ready"
                && message["profileLeaf"] == leaf
                && message["text"] == AUTHOR_TEXT
                && message["children"] == 0
                && message["tauri"] == "undefined"
        })
    }

    fn json(&self) -> Value {
        json!({"prepared":self.prepared,"author_load_started":self.author_load_started,
            "messages":self.messages,"retired":self.retired})
    }
}

struct BrowserOwner {
    app: Option<App<Wry>>,
    window: Option<Window<Wry>>,
    realm: Option<WindowsRealm>,
    observation: Option<BrowserEnvironmentExitObservation>,
    cache: Option<ProfileCache>,
    registration: Option<ProfileRegistration>,
    leaf: String,
    profile_path: Option<PathBuf>,
    registered_at: Option<u64>,
    retirement_at: Option<u64>,
    exit_deadline: Option<Instant>,
    creation_attempted: bool,
    current: Arc<AtomicBool>,
    callbacks: Arc<Mutex<CallbackEvidence>>,
}

impl BrowserOwner {
    fn new() -> Result<Self, String> {
        Ok(Self {
            app: None,
            window: None,
            realm: None,
            observation: None,
            cache: None,
            registration: None,
            leaf: format!("local-{}", crate::ipc::random_hex(24)?),
            profile_path: None,
            registered_at: None,
            retirement_at: None,
            exit_deadline: None,
            creation_attempted: false,
            current: Arc::new(AtomicBool::new(true)),
            callbacks: Arc::new(Mutex::new(CallbackEvidence::default())),
        })
    }

    fn realm_callbacks(&self) -> RealmCallbacks {
        let current = Arc::clone(&self.current);
        let reply_current = Arc::clone(&self.current);
        let received = Arc::clone(&self.callbacks);
        let retired = Arc::clone(&self.callbacks);
        let prepared = Arc::clone(&self.callbacks);
        let admitted = Arc::clone(&self.callbacks);
        RealmCallbacks::new(
            move || Ok(current.load(Ordering::Acquire)),
            move || Ok(reply_current.load(Ordering::Acquire)),
            move |body| {
                let mut evidence = received
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if evidence.messages.len() < 16 {
                    let value = if body.len() <= 1_024 {
                        serde_json::from_str(body).unwrap_or_else(|_| json!({"invalid_json":true}))
                    } else {
                        json!({"oversized_message":body.len()})
                    };
                    evidence.messages.push(value);
                }
            },
            move |reason| {
                let mut evidence = retired
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if evidence.retired.len() < 16 {
                    evidence.retired.push(format!("{reason:?}"));
                }
            },
        )
        .with_prepared_callback(move |state| {
            let mut evidence = prepared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if evidence.prepared.len() < 16 {
                evidence.prepared.push(format!("{state:?}"));
            }
        })
        .with_author_load_started_callback(move || {
            let mut evidence = admitted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            evidence.author_load_started = evidence.author_load_started.saturating_add(1);
        })
    }

    fn exercise(&mut self, fixture: &Fixture, report: &mut Value) -> Result<(), String> {
        fixture.write_new("author.js", AUTHOR_SCRIPT.as_bytes())?;
        let (mode, version) = yichen_webview_native::runtime::selection_policy()?;
        let bundle = if matches!(mode.as_str(), "fixed_version" | "bundled_preview") {
            let program_root = std::env::var_os(PROGRAM_ENV)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .ok_or("a private runtime requires the absolute fixture program root")?;
            Some(yichen_webview_native::runtime::BundledRuntime::from_program_root(&program_root)?)
        } else {
            None
        };
        report["runtime_policy"] = json!({"distribution_mode":mode,"required_version":version,
            "qualification":"original WindowsRealm::create and native Ready; exact controller runtime"});
        // A real Wry runtime, but no product setup, identity, database, plugin or AI owner.
        self.app = Some(
            tauri::Builder::<Wry>::default()
                .any_thread()
                .build(tauri::test::mock_context::<Wry, _>(
                    tauri::test::noop_assets(),
                ))
                .map_err(|error| format!("build isolated UI pump: {error}"))?,
        );
        let app = self.app.as_mut().ok_or("isolated UI pump missing")?;
        require(
            app.windows().is_empty() && app.webviews().is_empty(),
            "isolated App is not empty",
        )?;
        self.window = Some(
            tauri::window::WindowBuilder::new(&*app, WINDOW_LABEL)
                .title("U99 profile owner test")
                .inner_size(320.0, 180.0)
                .visible(false)
                .focused(false)
                .skip_taskbar(true)
                .build()
                .map_err(|error| format!("build native parent window: {error}"))?,
        );
        pump_once(app);
        require(
            app.webviews().is_empty(),
            "native parent unexpectedly owns a Tauri webview",
        )?;
        require(
            !self
                .window
                .as_ref()
                .ok_or("native parent missing")?
                .is_visible()
                .map_err(|error| format!("native parent visibility: {error}"))?,
            "native parent is visible",
        )?;
        self.cache = Some(
            ProfileCache::open(fixture.path.join("component-realms"))
                .map_err(|error| error.to_string())?,
        );
        let cache = self.cache.as_ref().ok_or("profile owner missing")?;
        let profile = cache
            .new_profile_path(&self.leaf)
            .map_err(|error| error.to_string())?;
        self.profile_path = Some(profile.clone());
        report["profile_path"] = json!(profile);
        report["profile_leaf"] = json!(self.leaf);
        require(
            profile == cache.root.join(MANAGED_DIRECTORY).join(&self.leaf),
            "profile path left original owner",
        )?;
        let assets = RealmAssets::new(
            Arc::from(AUTHOR_SCRIPT.as_bytes()),
            Arc::from(&b""[..]),
            BTreeMap::new(),
        )
        .map_err(|error| format!("fixed author assets: {error:?}"))?;
        self.creation_attempted = true;
        self.realm = Some(
            WindowsRealm::create(
                self.window.as_ref().ok_or("native parent missing")?,
                profile,
                bundle.as_ref(),
                assets,
                json!({"profileLeaf":self.leaf}),
                RealmLayout {
                    x: 0.0,
                    y: 0.0,
                    width: 320.0,
                    height: 180.0,
                    visible: true,
                },
                None,
                self.realm_callbacks(),
                None,
            )
            .map_err(|error| format!("original realm creation: {error:?}"))?,
        );
        self.registered_at = Some(crate::ipc::unix_time_ms()?);
        self.observation = Some(
            self.realm
                .as_ref()
                .ok_or("original realm missing")?
                .observe_browser_exit()
                .map_err(|error| format!("original exit observation: {error:?}"))?,
        );
        self.registration = Some(
            cache
                .register_created(
                    &self.leaf,
                    self.registered_at.ok_or("registration time missing")?,
                )
                .map_err(|error| error.to_string())?,
        );
        report["registration"] = self.verify_registration()?;
        let realm = self.realm.as_ref().ok_or("original realm missing")?;
        let evidence = Arc::clone(&self.callbacks);
        let leaf = self.leaf.clone();
        pump_until(
            self.app.as_mut().ok_or("isolated UI pump missing")?,
            Instant::now() + READY_TIMEOUT,
            || {
                let evidence = evidence
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if realm.preparation_state() == RealmPreparationState::Failed
                    || !evidence.retired.is_empty()
                {
                    return Err("original guard retired before author readiness".to_owned());
                }
                Ok(realm.preparation_state() == RealmPreparationState::Ready
                    && evidence.prepared.iter().any(|state| state == "Ready")
                    && evidence.author_load_started == 1
                    && evidence.author_ready(&leaf))
            },
        )
        .map_err(|error| format!("native Ready and actual DOM/IPC execution: {error}"))?;
        report["native_ready_and_author_executed"] = json!(true);
        realm
            .hide()
            .map_err(|error| format!("hide original realm: {error:?}"))?;
        pump_for(
            self.app.as_mut().ok_or("isolated UI pump missing")?,
            Duration::from_millis(500),
        );
        let observation = self
            .observation
            .as_ref()
            .ok_or("original observation missing")?;
        require(
            !observation.has_exited() && observation.exited_at_unix_ms().is_none(),
            "hide became a browser exit",
        )?;
        require(
            realm.preparation_state() == RealmPreparationState::Ready,
            "hide retired the guarded realm",
        )?;
        self.require_unreleased()?;
        let maintenance = cache
            .maintain(crate::ipc::unix_time_ms()?)
            .map_err(|error| error.to_string())?;
        require(
            maintenance.removed_profiles == 0
                && maintenance.removed_entries == 0
                && maintenance.entries.len() == 1
                && maintenance.entries[0].profile_leaf == self.leaf
                && maintenance.entries[0].disposition == ProfileMaintenanceDisposition::Active,
            "hidden realm lost its active profile responsibility",
        )?;
        report["hide"] = json!({"native_exit_observed":false,"release_marker_present":false,
            "profile_disposition":"Active","removed_profiles":0,"removed_entries":0});
        Ok(())
    }

    fn verify_registration(&self) -> Result<Value, String> {
        let cache = self.cache.as_ref().ok_or("profile owner missing")?;
        let registration = self.registration.as_ref().ok_or("registration missing")?;
        let state = cache
            .state
            .lock()
            .map_err(|_| "profile owner lock poisoned")?;
        let managed = state.managed.as_ref().ok_or("managed directory missing")?;
        let (record, file, digest): (RegistrationRecord, _, _) = read_record(
            &managed.private,
            &format!("{}{REGISTRATION_SUFFIX}", self.leaf),
        )
        .map_err(|error| error.to_string())?;
        record
            .validate(&self.leaf, &managed.owner_binding, &managed.binding)
            .map_err(|error| error.to_string())?;
        require(
            record == registration.inner.record
                && Some(record.registered_at_unix_ms) == self.registered_at,
            "registration readback differs from original owner or original time",
        )?;
        registration
            .inner
            .registration_file
            .matches(file)
            .map_err(|error| error.to_string())?;
        require(
            digest == registration.inner.registration_sha256,
            "registration digest changed",
        )?;
        let owner = NativeDirectory::open_trusted(&cache.root)
            .map_err(|error| format!("reopen owner: {error:?}"))?;
        record
            .owner_directory
            .matches(
                owner
                    .snapshot()
                    .map_err(|error| format!("snapshot owner: {error:?}"))?,
            )
            .map_err(|error| error.to_string())?;
        let reopened_managed = owner
            .open_directory(OsStr::new(MANAGED_DIRECTORY))
            .map_err(|error| format!("reopen managed: {error:?}"))?;
        record
            .managed_directory
            .matches(
                reopened_managed
                    .snapshot()
                    .map_err(|error| format!("snapshot managed: {error:?}"))?,
            )
            .map_err(|error| error.to_string())?;
        let directory = reopened_managed
            .open_directory(OsStr::new(&self.leaf))
            .map_err(|error| format!("reopen real profile: {error:?}"))?;
        record
            .profile_directory
            .matches(
                directory
                    .snapshot()
                    .map_err(|error| format!("snapshot real profile: {error:?}"))?,
            )
            .map_err(|error| error.to_string())?;
        require(
            self.profile_path.as_ref()
                == Some(
                    &cache
                        .root
                        .join(MANAGED_DIRECTORY)
                        .join(&record.profile_leaf),
                ),
            "registration refers to another path",
        )?;
        Ok(
            json!({"record":record,"registration_file":registration.inner.registration_file,
            "registration_sha256":digest,"owner_managed_and_profile_identity_reopened":true}),
        )
    }

    fn require_unreleased(&self) -> Result<(), String> {
        let cache = self.cache.as_ref().ok_or("profile owner missing")?;
        let registration = self.registration.as_ref().ok_or("registration missing")?;
        let state = cache
            .state
            .lock()
            .map_err(|_| "profile owner lock poisoned")?;
        let active = state
            .active
            .get(&self.leaf)
            .ok_or("active registration missing")?;
        require(
            Arc::ptr_eq(&active.registration, &registration.inner)
                && registration.inner.released_at.load(Ordering::Acquire) == 0,
            "hide released the original active registration",
        )?;
        let managed = state.managed.as_ref().ok_or("managed directory missing")?;
        require(
            matches!(
                managed
                    .directory
                    .metadata(OsStr::new(&format!("{}{RELEASE_SUFFIX}", self.leaf))),
                Err(NativeError::NotFound)
            ),
            "release marker exists before original browser exit",
        )
    }

    fn recover_observation(&mut self) -> Result<(), String> {
        if self.observation.is_none()
            && let Some(realm) = &self.realm
        {
            self.observation = Some(
                realm
                    .observe_browser_exit()
                    .map_err(|error| format!("cleanup original observation: {error:?}"))?,
            );
        }
        Ok(())
    }

    fn retire(&mut self, report: &mut Value) -> Result<(), String> {
        self.exit_deadline = Some(Instant::now() + EXIT_TIMEOUT);
        let now = crate::ipc::unix_time_ms();
        self.retirement_at = now.as_ref().ok().copied();
        self.current.store(false, Ordering::Release);
        if let Some(realm) = self.realm.take() {
            realm.retire_display(RealmRetirement::DisplayDropped);
            drop(realm);
            report["realm_retired_and_dropped"] = json!(true);
        }
        report["retirement_at_unix_ms"] = json!(self.retirement_at);
        now.map(|_| ()).map_err(String::from)
    }

    fn observe_and_release(&mut self, report: &mut Value) -> Result<(), String> {
        let Some(observation) = self.observation.as_ref() else {
            report["browser_exit"] =
                json!({"original_observation_available":false,"exit_confirmed":false});
            if self.creation_attempted {
                if let Some(app) = self.app.as_mut() {
                    pump_for(app, Duration::from_millis(500));
                }
                return Err(
                    "no original observation can confirm the attempted realm's browser exit".into(),
                );
            }
            return Ok(());
        };
        let app = self
            .app
            .as_mut()
            .ok_or("original UI pump unavailable during retirement")?;
        let waited = pump_until(
            app,
            self.exit_deadline.ok_or("retirement deadline missing")?,
            || Ok(observation.has_exited()),
        );
        let first_event = observation.exited_at_unix_ms();
        report["browser_exit"] = json!({"original_observation_available":true,"exit_confirmed":observation.has_exited(),
            "first_event_at_unix_ms":first_event});
        waited.map_err(|error| format!("original browser resource-release event: {error}"))?;
        let first_poll = crate::ipc::unix_time_ms()?;
        report["browser_exit"]["first_poll_at_unix_ms"] = json!(first_poll);
        let first_event = first_event
            .filter(|value| *value > 0)
            .ok_or("native first exit time unavailable; release not invented")?;
        require(
            self.retirement_at
                .is_some_and(|retirement| first_event >= retirement)
                && first_event <= first_poll,
            "native first exit time does not belong to this retirement interval",
        )?;
        // Deliberately consume the timestamp later without replacing its native first value.
        pump_for(app, Duration::from_millis(150));
        let mark_called_at = crate::ipc::unix_time_ms()?;
        report["browser_exit"]["later_poll_at_unix_ms"] = json!(mark_called_at);
        require(
            observation.has_exited() && observation.exited_at_unix_ms() == Some(first_event),
            "native first exit time changed on later observation",
        )?;
        require(
            mark_called_at > first_event,
            "later consumption is not later than native first exit",
        )?;
        let Some(registration) = self.registration.as_ref() else {
            report["release_skipped"] = json!("no successful original registration");
            return Ok(());
        };
        let cache = self
            .cache
            .as_ref()
            .ok_or("original profile owner unavailable")?;
        cache
            .mark_released(registration, first_event)
            .map_err(|error| error.to_string())?;
        report["mark_released_called_at_unix_ms"] = json!(mark_called_at);
        let now = crate::ipc::unix_time_ms()?;
        let maintenance = cache.maintain(now).map_err(|error| error.to_string())?;
        require(
            maintenance.removed_profiles == 0
                && maintenance.removed_entries == 0
                && maintenance.entries.len() == 1
                && maintenance.entries[0].profile_leaf == self.leaf
                && maintenance.entries[0].disposition == ProfileMaintenanceDisposition::NotExpired,
            "fresh released profile was not retained by original maintenance",
        )?;
        report["registration_after_exit"] = self.verify_registration()?;
        {
            let state = cache
                .state
                .lock()
                .map_err(|_| "profile owner lock poisoned")?;
            let managed = state.managed.as_ref().ok_or("managed directory missing")?;
            let (release, _, _): (ReleaseRecord, _, _) =
                read_record(&managed.private, &format!("{}{RELEASE_SUFFIX}", self.leaf))
                    .map_err(|error| error.to_string())?;
            require(
                release.exited_at_unix_ms == first_event
                    && registration.inner.released_at.load(Ordering::Acquire) == first_event
                    && !state.active.contains_key(&self.leaf),
                "release did not use the original first event",
            )?;
            require(
                !release_expired(
                    &registration.inner.record,
                    &registration.inner.registration_file,
                    &registration.inner.registration_sha256,
                    &release,
                    now,
                )
                .map_err(|error| error.to_string())?,
                "fresh real-browser profile unexpectedly expired",
            )?;
            report["release"] = json!(release);
            report["release_binds_original_registration_identity_and_digest"] = json!(true);
        }
        report["fresh_profile_maintenance"] = json!({"disposition":"NotExpired","removed_profiles":0,
            "removed_entries":0,"profile_and_both_markers_retained":true});
        Ok(())
    }

    fn destroy_window(&mut self, report: &mut Value) -> Result<(), String> {
        let was_created = self.window.is_some();
        let destroy = self.window.take().map(|window| window.destroy());
        let waited = if let Some(app) = self.app.as_mut() {
            let handle = app.handle().clone();
            pump_until(app, Instant::now() + WINDOW_TIMEOUT, move || {
                Ok(handle.get_window(WINDOW_LABEL).is_none())
            })
            .and_then(|_| {
                require(
                    app.windows().is_empty() && app.webviews().is_empty(),
                    "isolated App still owns a native window or Tauri webview",
                )
            })
        } else {
            Ok(())
        };
        if let Some(result) = destroy {
            result.map_err(|error| format!("destroy native parent: {error}"))?;
        }
        waited?;
        report["native_parent_destroyed"] = json!(was_created);
        Ok(())
    }

    fn forget_unconfirmed_cache(&mut self) -> Result<(), String> {
        let result = if let Some(cache) = self.cache.as_ref() {
            if let Some(registration) = self.registration.as_ref() {
                if registration.inner.released_at.load(Ordering::Acquire) == 0 {
                    cache
                        .abandon_unconfirmed(registration)
                        .map_err(|error| error.to_string())
                } else {
                    Ok(())
                }
            } else {
                cache
                    .abandon_pending(&self.leaf)
                    .map_err(|error| error.to_string())
            }
        } else {
            Ok(())
        };
        drop(self.registration.take());
        drop(self.cache.take());
        result
    }
}

#[derive(Default)]
struct Failures {
    errors: Vec<String>,
    first_panic: Option<Box<dyn Any + Send>>,
}

fn attempt(failures: &mut Failures, stage: &str, work: impl FnOnce() -> Result<(), String>) {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => failures.errors.push(format!("{stage}: {error}")),
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("non-string panic payload");
            let first = failures.errors.is_empty();
            failures.errors.push(format!("{stage}: panic: {message}"));
            if first {
                failures.first_panic = Some(payload);
            }
        }
    }
}

fn require(condition: bool, message: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned())
    }
}

#[allow(deprecated)]
fn pump_once(app: &mut App<Wry>) {
    app.run_iteration(|_, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            // Last-window destruction must not stop this test's original COM message pump.
            api.prevent_exit();
        }
    });
}

fn pump_until(
    app: &mut App<Wry>,
    deadline: Instant,
    mut done: impl FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    loop {
        pump_once(app);
        if done()? {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("bounded UI-pump deadline expired".into());
        }
        thread::sleep(PUMP_INTERVAL.min(remaining));
    }
}

fn pump_for(app: &mut App<Wry>, duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        pump_once(app);
        thread::sleep(PUMP_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

#[test]
#[ignore = "real qualified Windows WebView2; run this selector alone with --ignored --exact --test-threads=1 --nocapture"]
fn u99_real_browser_profile_owner_registers_first_exit_and_retains_fresh_profile() {
    let fixture = Fixture::create().expect("fresh project-local U99 browser fixture");
    let mut failures = Failures::default();
    let mut report = json!({"schema":"yichen.u99-real-browser-profile-owner.v1","status":"running",
        "fixture":fixture.path,"label_env":LABEL_ENV,
        "scope":"original ProfileCache owner plus real WindowsRealm only; not Desktop authenticated source, installation, distributed runtime or whole-product acceptance",
        "fixture_retained":true,"expired_cleanup_retested":false,"product_setup_registered":false,
        "deadlines_ms":{"ready":READY_TIMEOUT.as_millis(),"exit":EXIT_TIMEOUT.as_millis(),"native_window":WINDOW_TIMEOUT.as_millis()}});
    let mut owner = BrowserOwner::new().expect("native profile leaf");
    eprintln!("u99 real browser fixture: {}", fixture.path.display());
    attempt(&mut failures, "exercise", || {
        owner.exercise(&fixture, &mut report)
    });
    // Each cleanup phase remains reachable after any earlier error or assertion panic.
    attempt(&mut failures, "recover original observation", || {
        owner.recover_observation()
    });
    attempt(&mut failures, "retire original realm", || {
        owner.retire(&mut report)
    });
    attempt(&mut failures, "observe exit and release", || {
        owner.observe_and_release(&mut report)
    });
    attempt(&mut failures, "drop original observation", || {
        drop(owner.observation.take());
        Ok(())
    });
    attempt(&mut failures, "destroy native parent", || {
        owner.destroy_window(&mut report)
    });
    attempt(&mut failures, "release cache guards", || {
        owner.forget_unconfirmed_cache()
    });
    attempt(&mut failures, "cleanup isolated App", || {
        if let Some(app) = owner.app.take() {
            app.cleanup_before_exit();
            drop(app);
            report["app_cleanup_before_exit_completed"] = json!(true);
        }
        Ok(())
    });
    report["callbacks"] = owner
        .callbacks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .json();
    report["status"] = json!(if failures.errors.is_empty() {
        "passed"
    } else {
        "failed"
    });
    report["first_error"] = json!(failures.errors.first());
    report["errors"] = json!(failures.errors);
    attempt(&mut failures, "write retained report", || {
        let bytes = serde_json::to_vec_pretty(&report).map_err(|error| error.to_string())?;
        fixture.write_new("report.json", &bytes)
    });
    eprintln!(
        "u99 real browser report: {}",
        fixture.path.join("report.json").display()
    );
    if let Some(payload) = failures.first_panic {
        std::panic::resume_unwind(payload);
    }
    assert!(
        failures.errors.is_empty(),
        "{}; fixture retained at {}",
        failures.errors.join("; "),
        fixture.path.display()
    );
}
