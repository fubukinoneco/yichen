use yichen_contracts::{SystemActivitySnapshot, WorkbenchTaskActivityCounts};

pub(super) fn require_idle(snapshot: &SystemActivitySnapshot) -> Result<(), &'static str> {
    if snapshot.workbench_tasks_has_more {
        return Err("maintenance.update.activity_in_progress");
    }
    let (Some(active), Some(pending), Some(tasks)) = (
        snapshot.beichen_active_requests,
        snapshot.beichen_pending_requests,
        snapshot.workbench_tasks,
    ) else {
        return Err("maintenance.update.activity_unavailable");
    };
    if !snapshot.errors.is_empty() {
        return Err("maintenance.update.activity_unavailable");
    }
    if active != 0 || pending != 0 || tasks != WorkbenchTaskActivityCounts::default() {
        return Err("maintenance.update.activity_in_progress");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{SystemActivityReadError, SystemActivitySource};

    #[test]
    fn known_idle_counts_do_not_depend_on_service_process_presence() {
        let mut snapshot = SystemActivitySnapshot::idle(1);
        assert_eq!(require_idle(&snapshot), Ok(()));
        snapshot.beichen_running = None;
        snapshot.workbench_running = Some(true);
        assert_eq!(require_idle(&snapshot), Ok(()));
    }

    #[test]
    fn any_observed_nonterminal_activity_blocks_maintenance() {
        let idle = SystemActivitySnapshot::idle(1);
        let active = Err("maintenance.update.activity_in_progress");
        for snapshot in [
            SystemActivitySnapshot { beichen_active_requests: Some(1), ..idle.clone() },
            SystemActivitySnapshot { beichen_pending_requests: Some(1), ..idle.clone() },
            SystemActivitySnapshot { workbench_tasks_has_more: true, ..idle.clone() },
        ] {
            assert_eq!(require_idle(&snapshot), active);
        }
        for tasks in [
            WorkbenchTaskActivityCounts { queued: 1, ..Default::default() },
            WorkbenchTaskActivityCounts { active: 1, ..Default::default() },
            WorkbenchTaskActivityCounts { waiting: 1, ..Default::default() },
            WorkbenchTaskActivityCounts { cancelling: 1, ..Default::default() },
            WorkbenchTaskActivityCounts { finalizing: 1, ..Default::default() },
        ] {
            let snapshot = SystemActivitySnapshot { workbench_tasks: Some(tasks), ..idle.clone() };
            assert_eq!(require_idle(&snapshot), active);
        }
    }

    #[test]
    fn missing_counts_and_explicit_read_errors_never_mean_idle() {
        let idle = SystemActivitySnapshot::idle(1);
        let unknown = Err("maintenance.update.activity_unavailable");
        for snapshot in [
            SystemActivitySnapshot { beichen_active_requests: None, ..idle.clone() },
            SystemActivitySnapshot { beichen_pending_requests: None, ..idle.clone() },
            SystemActivitySnapshot { workbench_tasks: None, ..idle.clone() },
            SystemActivitySnapshot {
                errors: vec![SystemActivityReadError {
                    source: SystemActivitySource::LlmWorkbench,
                    code: "system_activity.workbench_timeout".into(),
                }],
                ..idle
            },
        ] {
            assert_eq!(require_idle(&snapshot), unknown);
        }
    }
}
