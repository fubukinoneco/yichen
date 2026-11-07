use yichen_contracts::ServerPixelRoomPresenceActivity;
use yichen_runtime::{ProcessHealth, ProcessPhase};
use yichen_server::{
    PostgresMembershipStore, PostgresPixelRoomStore, ServerPixelRoomBeichenPresenceUpdate,
};

use crate::auth::DesktopIdentityState;
use crate::beichen::{DesktopBeichenProcessPresence, DesktopBeichenState};
use crate::postgres::DesktopPostgresState;
use crate::server_runtime_material::{DesktopServerRootCondition, DesktopServerRuntimeMaterial};

const PUBLISH_RETRY_INTERVAL_MS: u64 = 5_000;
const PUBLISH_MATERIAL_REVALIDATION_INTERVAL_MS: u64 = 60_000;
pub(crate) const ROOM_STATUS_READ_INTERVAL_MS: u64 = 60_000;

#[derive(Clone, Debug, PartialEq, Eq)]
struct BeichenPresenceProjection {
    activity: ServerPixelRoomPresenceActivity,
    status_text: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PublishedPresence {
    person_id: String,
    device_id: String,
    projection: BeichenPresenceProjection,
    validated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PresenceAttempt {
    person_id: String,
    device_id: String,
    projection: BeichenPresenceProjection,
    attempted_at_unix_ms: u64,
}

#[derive(Default)]
pub(crate) struct BeichenPresencePublishGate {
    last_attempt: Option<PresenceAttempt>,
    published: Option<PublishedPresence>,
    last_inspection_at_unix_ms: Option<u64>,
    idle_inspections: u8,
}

impl BeichenPresencePublishGate {
    pub(crate) fn read_interval_ms(&self) -> u64 {
        let minutes = match self.idle_inspections {
            0..=2 => 1,
            3..=5 => 2,
            6..=8 => 3,
            _ => 5,
        };
        ROOM_STATUS_READ_INTERVAL_MS * minutes
    }

    fn begin_inspection(&mut self, now_unix_ms: u64, force: bool) -> bool {
        if self.last_inspection_at_unix_ms.is_some_and(|previous| {
            !force && now_unix_ms >= previous && now_unix_ms - previous < self.read_interval_ms()
        }) {
            return false;
        }
        self.last_inspection_at_unix_ms = Some(now_unix_ms);
        if force {
            self.idle_inspections = 0;
        }
        true
    }

    fn should_inspect_server_material(
        &mut self,
        person_id: &str,
        device_id: &str,
        projection: &BeichenPresenceProjection,
        now_unix_ms: u64,
    ) -> bool {
        if self.published.as_ref().is_some_and(|published| {
            published.person_id == person_id
                && published.device_id == device_id
                && published.projection == *projection
                && now_unix_ms >= published.validated_at_unix_ms
                && now_unix_ms - published.validated_at_unix_ms
                    < PUBLISH_MATERIAL_REVALIDATION_INTERVAL_MS
        }) {
            return false;
        }
        if self.last_attempt.as_ref().is_some_and(|last_attempt| {
            last_attempt.person_id == person_id
                && last_attempt.device_id == device_id
                && last_attempt.projection == *projection
                && now_unix_ms >= last_attempt.attempted_at_unix_ms
                && now_unix_ms - last_attempt.attempted_at_unix_ms < PUBLISH_RETRY_INTERVAL_MS
        }) {
            return false;
        }
        self.last_attempt = Some(PresenceAttempt {
            person_id: person_id.to_owned(),
            device_id: device_id.to_owned(),
            projection: projection.clone(),
            attempted_at_unix_ms: now_unix_ms,
        });
        true
    }

    fn record_success(
        &mut self,
        person_id: &str,
        device_id: &str,
        projection: BeichenPresenceProjection,
        now_unix_ms: u64,
    ) {
        self.last_attempt = None;
        self.published = Some(PublishedPresence {
            person_id: person_id.to_owned(),
            device_id: device_id.to_owned(),
            projection,
            validated_at_unix_ms: now_unix_ms,
        });
    }
}

pub(crate) fn publish_beichen_presence_once(
    identity: &DesktopIdentityState,
    beichen: &DesktopBeichenState,
    postgres: &DesktopPostgresState,
    gate: &mut BeichenPresencePublishGate,
    now_unix_ms: u64,
    force: bool,
) -> Result<(), &'static str> {
    if now_unix_ms == 0 || beichen.is_shutting_down() || !gate.begin_inspection(now_unix_ms, force)
    {
        return Ok(());
    }
    let Some((person_id, device_id)) =
        identity.with_authenticated_owner_initialization_material(|person, device| {
            (
                person.person_id().as_str().to_owned(),
                device.license().device_id().as_str().to_owned(),
            )
        })?
    else {
        return Ok(());
    };
    let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(
        &postgres.primary_server_root(),
        now_unix_ms,
    )?;
    if inspection.condition != DesktopServerRootCondition::Ready {
        return Ok(());
    }
    let license = inspection
        .public_material
        .ok_or("server.runtime_material_invalid")?
        .license;
    let workspace_id = license.claims.workspace_id.clone();
    let Some(client) =
        postgres.try_connect_primary_server_database_if_running_with_license(identity, &license)?
    else {
        return Ok(());
    };
    let membership = PostgresMembershipStore::new(client);
    let owner = membership
        .owner(&workspace_id)
        .map_err(|_| "server.owner_unavailable")?;
    if owner.person_id != person_id || owner.device_id != device_id {
        return Err("server.owner_authentication_required");
    }
    let mut client = membership
        .into_client()
        .map_err(|_| "server.owner_unavailable")?;
    // The saved server publication switch is the sole enable source. Disabled
    // rooms never inspect Beichen or publish an activity projection.
    let enabled = client
        .query_opt(
            "SELECT enabled FROM yichen_server.workspace_content_exports
             WHERE workspace_id = $1 AND content_id = 'server.pixel_room'",
            &[&workspace_id],
        )
        .map_err(|_| "server.pixel_room_enabled_unavailable")?
        .is_some_and(|row| row.get::<_, bool>(0));
    if !enabled {
        gate.published = None;
        gate.last_attempt = None;
        return Ok(());
    }
    let Some(process) = beichen.process_presence_snapshot()? else {
        return Ok(());
    };
    let mut projection = project_beichen_process_presence(process);
    if let Some(activity) = beichen.activity_snapshot(&person_id, &workspace_id)? {
        use yichen_contracts::{BeichenActivityChannel as Channel, BeichenActivityPhase as Phase};
        if let Some(channel) = activity
            .channels
            .iter()
            .find(|item| item.channel != Channel::Qq)
        {
            projection.activity = ServerPixelRoomPresenceActivity::Status;
            projection.status_text = match channel.phase {
                Phase::Queued => "等待处理",
                Phase::Thinking => "思考中",
                Phase::Tool => "使用工具中",
                Phase::Responding => "回复中",
                Phase::Waiting => "等待输入",
            };
        } else if activity
            .channels
            .iter()
            .any(|item| item.channel == Channel::Qq)
        {
            projection.activity = ServerPixelRoomPresenceActivity::Status;
            projection.status_text = "正在聊 QQ";
        }
    }
    if projection.activity == ServerPixelRoomPresenceActivity::Idle {
        gate.idle_inspections = gate.idle_inspections.saturating_add(1);
    } else {
        gate.idle_inspections = 0;
    }
    if !gate.should_inspect_server_material(&person_id, &device_id, &projection, now_unix_ms) {
        return Ok(());
    }
    PostgresPixelRoomStore::new(client)
        .update_beichen_system_presence(&ServerPixelRoomBeichenPresenceUpdate {
            workspace_id: workspace_id.clone(),
            activity: projection.activity,
            status_text: projection.status_text.to_owned(),
            updated_at_unix_ms: now_unix_ms,
        })
        .map_err(|_| "server.pixel_room_system_presence_unavailable")?;
    gate.record_success(&person_id, &device_id, projection, now_unix_ms);
    Ok(())
}

fn project_beichen_process_presence(
    process: DesktopBeichenProcessPresence,
) -> BeichenPresenceProjection {
    let (activity, status_text) = match process.phase {
        ProcessPhase::Running if process.conversation_active => {
            (ServerPixelRoomPresenceActivity::Status, "Working")
        }
        ProcessPhase::Running => match process.health {
            ProcessHealth::Unhealthy => (ServerPixelRoomPresenceActivity::Idle, "Unavailable"),
            ProcessHealth::Degraded => (ServerPixelRoomPresenceActivity::Idle, "Needs attention"),
            ProcessHealth::Pending => (ServerPixelRoomPresenceActivity::Idle, "Starting"),
            ProcessHealth::NotApplicable | ProcessHealth::Healthy => {
                (ServerPixelRoomPresenceActivity::Idle, "Available")
            }
        },
        ProcessPhase::Starting => (ServerPixelRoomPresenceActivity::Idle, "Starting"),
        ProcessPhase::Stopping => (ServerPixelRoomPresenceActivity::Idle, "Stopping"),
        ProcessPhase::RestartBackoff => (ServerPixelRoomPresenceActivity::Idle, "Restarting"),
        ProcessPhase::RestartExhausted => (ServerPixelRoomPresenceActivity::Idle, "Unavailable"),
        ProcessPhase::Stopped => (ServerPixelRoomPresenceActivity::Idle, "Offline"),
    };
    BeichenPresenceProjection {
        activity,
        status_text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_inspection_is_bounded_before_process_or_database_work() {
        let mut gate = BeichenPresencePublishGate::default();
        assert!(gate.begin_inspection(10_000, false));
        assert!(!gate.begin_inspection(10_001, false));
        assert!(!gate.begin_inspection(69_999, false));
        assert!(gate.begin_inspection(70_000, false));
        assert!(gate.begin_inspection(70_001, true));
        gate.idle_inspections = 9;
        assert_eq!(gate.read_interval_ms(), 300_000);
        assert!(gate.begin_inspection(70_002, true));
        assert_eq!(gate.read_interval_ms(), 60_000);
        assert!(gate.begin_inspection(1, false));
    }

    #[test]
    fn process_projection_uses_only_read_only_supervisor_facts() {
        assert_eq!(
            project_beichen_process_presence(DesktopBeichenProcessPresence {
                phase: ProcessPhase::Running,
                health: ProcessHealth::Healthy,
                conversation_active: false,
            }),
            BeichenPresenceProjection {
                activity: ServerPixelRoomPresenceActivity::Idle,
                status_text: "Available",
            }
        );
        assert_eq!(
            project_beichen_process_presence(DesktopBeichenProcessPresence {
                phase: ProcessPhase::Running,
                health: ProcessHealth::Healthy,
                conversation_active: true,
            })
            .status_text,
            "Working"
        );
        assert_eq!(
            project_beichen_process_presence(DesktopBeichenProcessPresence {
                phase: ProcessPhase::RestartExhausted,
                health: ProcessHealth::Unhealthy,
                conversation_active: false,
            }),
            BeichenPresenceProjection {
                activity: ServerPixelRoomPresenceActivity::Idle,
                status_text: "Unavailable",
            }
        );
    }

    #[test]
    fn publisher_retries_failures_but_revalidates_success_at_a_bound() {
        let projection = BeichenPresenceProjection {
            activity: ServerPixelRoomPresenceActivity::Status,
            status_text: "Available",
        };
        let mut gate = BeichenPresencePublishGate::default();
        assert!(gate.should_inspect_server_material("person-a", "device-a", &projection, 10_000));
        assert!(!gate.should_inspect_server_material("person-a", "device-a", &projection, 14_999,));
        assert!(gate.should_inspect_server_material("person-a", "device-a", &projection, 15_000,));
        gate.record_success("person-a", "device-a", projection.clone(), 15_000);
        assert!(!gate.should_inspect_server_material("person-a", "device-a", &projection, 30_000,));
        assert!(gate.should_inspect_server_material("person-a", "device-a", &projection, 75_000,));
        gate.record_success("person-a", "device-a", projection.clone(), 75_000);

        let changed = BeichenPresenceProjection {
            activity: ServerPixelRoomPresenceActivity::Status,
            status_text: "Working",
        };
        assert!(gate.should_inspect_server_material("person-a", "device-a", &changed, 76_000,));
        gate.record_success("person-a", "device-a", changed.clone(), 76_000);
        assert!(!gate.should_inspect_server_material("person-a", "device-a", &changed, 90_000,));
        assert!(gate.should_inspect_server_material("person-b", "device-a", &changed, 90_000,));
    }

    #[test]
    fn publisher_backoff_is_scoped_to_identity_and_projection() {
        let available = BeichenPresenceProjection {
            activity: ServerPixelRoomPresenceActivity::Status,
            status_text: "Available",
        };
        let working = BeichenPresenceProjection {
            activity: ServerPixelRoomPresenceActivity::Status,
            status_text: "Working",
        };
        let mut gate = BeichenPresencePublishGate::default();

        assert!(gate.should_inspect_server_material("person-a", "device-a", &available, 10_000));
        assert!(!gate.should_inspect_server_material("person-a", "device-a", &available, 11_000));
        assert!(gate.should_inspect_server_material("person-a", "device-a", &working, 11_000));
        assert!(gate.should_inspect_server_material("person-b", "device-a", &working, 11_001));

        gate.record_success("person-b", "device-a", working, 11_001);
        assert!(gate.last_attempt.is_none());
    }
}
