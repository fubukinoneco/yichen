use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tauri::Window;
use yichen_component_realm::{
    RealmCallbacks, RealmError, RealmLayout, RealmPreparationState, RealmRetirement,
    ScopedMediaHandler, WindowsRealm,
};
use yichen_webview_native::{BrowserEnvironmentExitObservation, ClipRect, ClipRegion};

use crate::component_local_profile_cache::ProfileRegistration;

use super::*;

thread_local! {
    static REALMS: RefCell<BTreeMap<String, RealmOwner>> = const { RefCell::new(BTreeMap::new()) };
    static RETIRED_PROFILES: RefCell<VecDeque<RetiredProfile>> = const { RefCell::new(VecDeque::new()) };
}

const MAX_RETIRED_PROFILES: usize = 64;
const PROFILE_OBSERVATION_LIMIT: Duration = Duration::from_secs(10 * 60);

struct RealmOwner {
    realm: Rc<WindowsRealm>,
    observation: BrowserEnvironmentExitObservation,
    profile: Arc<CreatedProfile>,
}

pub(super) struct CreatedProfile {
    cache: Arc<ProfileCache>,
    port: String,
    created_at: u64,
    registration: Mutex<RegistrationState<ProfileRegistration>>,
}

enum RegistrationState<R> {
    Pending,
    Registered(R),
    Released,
    Abandoned,
}

impl<R: Clone> RegistrationState<R> {
    fn accept(&mut self, registration: R) -> Result<(), R> {
        if matches!(self, Self::Pending) {
            *self = Self::Registered(registration);
            Ok(())
        } else {
            Err(registration)
        }
    }

    fn release_candidate(&self) -> Option<R> {
        match self {
            Self::Registered(registration) => Some(registration.clone()),
            _ => None,
        }
    }

    fn released(&mut self) {
        if matches!(self, Self::Registered(_)) {
            *self = Self::Released;
        }
    }

    fn abandon(&mut self) -> Option<R> {
        if matches!(self, Self::Released) {
            return None;
        }
        match std::mem::replace(self, Self::Abandoned) {
            Self::Registered(registration) => Some(registration),
            _ => None,
        }
    }

    fn finished(&self) -> bool {
        matches!(self, Self::Released | Self::Abandoned)
    }
}

impl CreatedProfile {
    pub(super) fn register(&self) -> Result<(), &'static str> {
        let registration = match self.cache.register_created(&self.port, self.created_at) {
            Ok(registration) => registration,
            Err(_) => {
                self.abandon();
                return Err("component.local_bundle.profile_registration_failed");
            }
        };
        let accepted = self
            .registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .accept(registration);
        if let Err(registration) = accepted {
            // A retirement limit may have abandoned this owner while its
            // registration write was in flight. Do not leave its handle alive.
            let _ = self.cache.abandon_unconfirmed(&registration);
            return Err(STALE);
        }
        Ok(())
    }

    pub(super) fn release(&self, exited_at: u64) -> Result<(), &'static str> {
        let registration = self
            .registration
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .release_candidate();
        let Some(registration) = registration else {
            // Native retirement can race the one registration operation.
            return Ok(());
        };
        self.cache
            .mark_released(&registration, exited_at)
            .map_err(|_| "component.local_bundle.profile_release_deferred")?;
        self.registration
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .released();
        Ok(())
    }

    pub(super) fn abandon(&self) {
        let registration = self
            .registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .abandon();
        // These two cache operations only forget memory/native guards. Neither
        // writes a release, reads a profile, nor removes any disk object.
        let abandoned = if let Some(registration) = registration {
            self.cache.abandon_unconfirmed(&registration)
        } else {
            self.cache.abandon_pending(&self.port)
        };
        if let Err(error) = abandoned {
            eprintln!("component profile responsibility retained: {error}");
        }
    }

    fn finished(&self) -> bool {
        self.registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finished()
    }
}

struct RetiredProfile {
    observation: Option<BrowserEnvironmentExitObservation>,
    profile: Arc<CreatedProfile>,
    exited_at: Option<u64>,
    phase_started: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum RetirementAction {
    Wait,
    Release(u64),
    Abandon,
}

fn retirement_action(
    observation: Option<(bool, Option<u64>)>,
    exited_at: Option<u64>,
    elapsed: Duration,
) -> RetirementAction {
    match observation {
        Some((true, Some(actual))) if actual > 0 => RetirementAction::Release(actual),
        Some((true, _)) => RetirementAction::Abandon,
        _ if elapsed >= PROFILE_OBSERVATION_LIMIT => RetirementAction::Abandon,
        None => exited_at
            .filter(|actual| *actual > 0)
            .map(RetirementAction::Release)
            .unwrap_or(RetirementAction::Abandon),
        _ => RetirementAction::Wait,
    }
}

impl RetiredProfile {
    fn refresh(&mut self, now: Instant) -> bool {
        if self.profile.finished() {
            return false;
        }
        let observation = self
            .observation
            .as_ref()
            .map(|observation| (observation.has_exited(), observation.exited_at_unix_ms()));
        match retirement_action(
            observation,
            self.exited_at,
            now.saturating_duration_since(self.phase_started),
        ) {
            RetirementAction::Wait => true,
            RetirementAction::Release(actual) => {
                if self.observation.take().is_some() {
                    // The remaining bounded retry entry has no COM environment.
                    self.phase_started = now;
                }
                self.exited_at = Some(actual);
                true
            }
            RetirementAction::Abandon => false,
        }
    }
}

fn refresh_retired(
    profiles: &mut VecDeque<RetiredProfile>,
    now: Instant,
) -> Vec<Arc<CreatedProfile>> {
    let mut abandoned = Vec::new();
    profiles.retain_mut(|entry| {
        let keep = entry.refresh(now);
        if !keep && !entry.profile.finished() {
            abandoned.push(Arc::clone(&entry.profile));
        }
        keep
    });
    abandoned
}

fn enqueue_retired(
    profiles: &mut VecDeque<RetiredProfile>,
    mut retired: RetiredProfile,
    now: Instant,
) -> Vec<Arc<CreatedProfile>> {
    let mut abandoned = refresh_retired(profiles, now);
    if retired.refresh(now) {
        while profiles.len() >= MAX_RETIRED_PROFILES {
            if let Some(expired) = profiles.pop_front() {
                abandoned.push(expired.profile);
            }
        }
        profiles.push_back(retired);
    } else if !retired.profile.finished() {
        abandoned.push(retired.profile);
    }
    abandoned
}

pub(super) struct ProfileUpkeep {
    pub(super) releases: Vec<(Arc<CreatedProfile>, u64)>,
    pub(super) abandoned: Vec<Arc<CreatedProfile>>,
}

pub(super) fn reap_profiles() -> ProfileUpkeep {
    RETIRED_PROFILES.with(|profiles| {
        let mut profiles = profiles.borrow_mut();
        let now = Instant::now();
        let abandoned = refresh_retired(&mut profiles, now);
        let releases = profiles
            .iter()
            .filter_map(|entry| {
                entry
                    .exited_at
                    .map(|actual| (Arc::clone(&entry.profile), actual))
            })
            .collect();
        ProfileUpkeep {
            releases,
            abandoned,
        }
    })
}

pub(super) fn abandon_profiles(profiles: Vec<Arc<CreatedProfile>>) {
    if !profiles.is_empty() {
        // This is one bounded tail of the current retirement operation, not a
        // timer or a persistent worker. No UI thread waits on the cache lock.
        std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
            for profile in profiles {
                profile.abandon();
            }
        }));
    }
}

pub(super) fn with_realm<T>(
    reference: &str,
    work: impl FnOnce(&WindowsRealm) -> Result<T, RealmError>,
) -> Result<T, &'static str> {
    let realm = REALMS
        .with(|realms| {
            realms
                .borrow()
                .get(reference)
                .map(|owner| Rc::clone(&owner.realm))
        })
        .ok_or(STALE)?;
    work(&realm).map_err(|_| "component.local_bundle.realm_operation_failed")
}

pub(super) fn create(
    app: &AppHandle,
    window: &Window,
    profile: PathBuf,
    profiles: Arc<ProfileCache>,
    assets: RealmAssets,
    record: &Arc<InstanceRealm>,
) -> Result<Arc<CreatedProfile>, &'static str> {
    record.current(app)?;
    let reference = &record.runtime.source.canonical_runtime_ref;
    if REALMS.with(|realms| realms.borrow().contains_key(reference)) {
        return Err("component.local_bundle.realm_duplicate");
    }
    let (renderer, style) = {
        let state = record.state.lock().map_err(|_| UNAVAILABLE)?;
        let first = state.attachments.entries.values().next().ok_or(INVALID)?;
        (
            first.renderer_id.clone(),
            first.binding.viewport_style_id.clone(),
        )
    };
    let bootstrap = json!({"componentId":record.runtime.source.component_id,
        "instanceId":record.runtime.source.instance_id,"workspaceId":record.runtime.source.workspace_id,
        "rendererId":renderer,"viewportStyleId":style,"portId":record.port_id});
    let current_app = app.clone();
    let current_record = Arc::clone(record);
    let reply_app = app.clone();
    let reply_record = Arc::clone(record);
    let receive_app = app.clone();
    let receive_record = Arc::clone(record);
    let retired_app = app.clone();
    let retired_record = Arc::clone(record);
    let prepared_app = app.clone();
    let prepared_record = Arc::clone(record);
    let author_app = app.clone();
    let author_record = Arc::clone(record);
    let media_app = app.clone();
    let media_record = Arc::clone(record);
    let media = ScopedMediaHandler::new(move |request, responder| {
        let current_app = media_app.clone();
        let current_record = Arc::clone(&media_record);
        crate::media_source::captured_component_media_source_protocol(
            &media_app,
            &media_record.source,
            move || current_record.current(&current_app),
            request,
            move |response| responder.respond(response),
        );
    });
    let callbacks = RealmCallbacks::new(
        move || Ok(current_record.current(&current_app).is_ok()),
        move || Ok(reply_record.current(&reply_app).is_ok()),
        move |body| receive_author(&receive_app, &receive_record, body),
        move |_| {
            retire_record(
                &retired_app,
                &retired_record,
                "component.local_bundle.realm_failed",
            )
        },
    )
    .with_prepared_callback(move |prepared| {
        if let Ok(mut state) = prepared_record.state.lock() {
            state.native_state = match prepared {
                RealmPreparationState::Pending => "initializing",
                RealmPreparationState::Ready => "ready",
                RealmPreparationState::Failed => "failed",
            };
            if prepared == RealmPreparationState::Failed {
                state.media_protocol_available = false;
            }
        }
        prepared_record.emit_surfaces(&prepared_app);
        // Ready only attests the native guard. Entry readiness and React mount
        // arrive later through their own captured acknowledgements.
    })
    .with_author_load_started_callback(move || {
        // This callback runs only after this controller installed the handler,
        // native guards and verified connection policy, before author code runs.
        if author_record.current(&author_app).is_ok()
            && let Ok(mut state) = author_record.state.lock()
            && !author_record.retired.load(Ordering::Acquire)
        {
            state.media_protocol_available = true;
        }
    });
    let clip = ClipRegion::new(1, 1, Vec::new()).map_err(|_| INVALID)?;
    let webview_runtime = app.try_state::<crate::webview2::SelectedRuntime>()
        .ok_or("component.local_bundle.realm_creation_failed")?;
    let realm = WindowsRealm::create(
        window,
        profile,
        webview_runtime.bundled_runtime(),
        assets,
        bootstrap,
        RealmLayout {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            visible: false,
        },
        Some(&clip),
        callbacks,
        Some(media),
    )
    .map_err(|_| "component.local_bundle.realm_creation_failed")?;
    let created_at = crate::ipc::unix_time_ms()?;
    let observation = realm
        .observe_browser_exit()
        .map_err(|_| "component.local_bundle.profile_observation_unavailable")?;
    let profile = Arc::new(CreatedProfile {
        cache: profiles,
        port: record.port_id.clone(),
        created_at,
        registration: Mutex::new(RegistrationState::Pending),
    });
    REALMS.with(|realms| {
        realms.borrow_mut().insert(
            reference.clone(),
            RealmOwner {
                realm: Rc::new(realm),
                observation,
                profile: Arc::clone(&profile),
            },
        )
    });
    if record.current(app).is_err() {
        // A source can retire during native creation. Keep the successful
        // creation/observation responsibility, but release its native display.
        retire_record(app, record, STALE);
        retire(reference);
    }
    Ok(profile)
}

pub(super) fn present(app: &AppHandle, record: &Arc<InstanceRealm>) -> Result<(), &'static str> {
    if !REALMS.with(|realms| {
        realms
            .borrow()
            .contains_key(&record.runtime.source.canonical_runtime_ref)
    }) {
        // A second attachment can arrive before the first creation is dispatched.
        return Ok(());
    }
    let window = app.get_window("main").ok_or(UNAVAILABLE)?;
    let scale = window.scale_factor().map_err(|_| UNAVAILABLE)?;
    let size = window.inner_size().map_err(|_| UNAVAILABLE)?;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(INVALID);
    }
    if size.width == 0 || size.height == 0 {
        return with_realm(&record.runtime.source.canonical_runtime_ref, |realm| {
            realm.hide()
        });
    }
    let (snapshot, clip, visible, ready) = {
        let mut state = record.state.lock().map_err(|_| UNAVAILABLE)?;
        let original_count = state.attachments.entries.len();
        state.attachments.entries.retain(|_, entry| {
            app.state::<DesktopComponentState>()
                .capture_local_runtime_view(
                    &record.runtime.source.person_id,
                    &record.runtime.source.workspace_id,
                    &entry.binding.binding_id,
                    entry.binding.revision,
                )
                .is_ok_and(|(_, source)| Arc::ptr_eq(&source, &record.source))
        });
        if state.attachments.entries.len() != original_count {
            state.attachments.advance()?;
        }
        let clip = presentation_clip(&state.attachments, size.width, size.height, scale)?;
        let visible = state
            .attachments
            .entries
            .values()
            .any(|entry| entry.visible && !entry.regions.is_empty());
        (
            state.attachments.snapshot(),
            clip,
            visible,
            state.entry_ready && state.native_state == "ready",
        )
    };
    with_realm(&record.runtime.source.canonical_runtime_ref, |realm| {
        // Framework geometry is logical desktop units; HWND regions are physical.
        realm.layout(
            RealmLayout {
                x: 0.0,
                y: 0.0,
                width: f64::from(size.width) / scale,
                height: f64::from(size.height) / scale,
                visible: visible && ready,
            },
            Some(&clip),
        )?;
        if ready {
            realm.post_json(&snapshot)?;
        }
        Ok(())
    })
}

pub(super) fn retire(reference: &str) {
    let owner = REALMS.with(|realms| realms.borrow_mut().remove(reference));
    if let Some(RealmOwner {
        realm,
        observation,
        profile,
    }) = owner
    {
        realm.retire_display(RealmRetirement::DisplayDropped);
        // Hiding is not browser release. Drop the original realm/WebView/context
        // before retaining only the original process-exit observation.
        drop(realm);
        let now = Instant::now();
        let retired = RetiredProfile {
            observation: Some(observation),
            profile,
            exited_at: None,
            phase_started: now,
        };
        let abandoned = RETIRED_PROFILES
            .with(|profiles| enqueue_retired(&mut profiles.borrow_mut(), retired, now));
        abandon_profiles(abandoned);
    }
}

fn presentation_clip(
    attachments: &AttachmentSet,
    width: u32,
    height: u32,
    scale: f64,
) -> Result<ClipRegion, &'static str> {
    let mut rectangles = Vec::new();
    for entry in attachments.entries.values().filter(|entry| entry.visible) {
        for region in &entry.regions {
            // Round inward so fractional DPI cannot reveal clipped neighbouring UI.
            let left = (f64::from(entry.bounds.x + region.x) * scale)
                .ceil()
                .clamp(0.0, f64::from(width)) as u32;
            let top = (f64::from(entry.bounds.y + region.y) * scale)
                .ceil()
                .clamp(0.0, f64::from(height)) as u32;
            let right = (f64::from(entry.bounds.x + region.x + region.width) * scale)
                .floor()
                .clamp(0.0, f64::from(width)) as u32;
            let bottom = (f64::from(entry.bounds.y + region.y + region.height) * scale)
                .floor()
                .clamp(0.0, f64::from(height)) as u32;
            if right > left && bottom > top {
                rectangles.push(ClipRect {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                });
            }
            if rectangles.len() > yichen_webview_native::MAX_CLIP_REGIONS {
                return Err("component.local_bundle.clip_limit");
            }
        }
    }
    ClipRegion::new(width, height, rectangles).map_err(|_| "component.local_bundle.clip_invalid")
}

#[cfg(test)]
#[path = "component_local_realm_windows_tests.rs"]
mod tests;
