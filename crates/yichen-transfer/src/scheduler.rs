//! Explicit bounded source/member round-robin. Each lease is one chunk quantum;
//! releasing an unfinished task puts it at the tail of its FIFO lane.
use std::collections::{BTreeMap, VecDeque};

use crate::core::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrafficClass {
    Control,
    Realtime,
    Bulk,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTransfer {
    pub transfer_id: String,
    pub source_id: String,
    /// Authenticated server member, trusted-device owner or local caller. Not person JSON.
    pub principal_id: String,
    pub class: TrafficClass,
    pub quantum_bytes: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct SchedulerLimits {
    pub max_tasks: usize,
    pub reserved_control_tasks: usize,
    pub reserved_realtime_tasks: usize,
    pub max_tasks_per_source: usize,
    pub max_tasks_per_principal: usize,
    pub max_bulk_parallel: usize,
    pub max_bulk_per_source: usize,
    pub max_bulk_per_principal: usize,
    pub max_control_parallel: usize,
    pub max_realtime_parallel: usize,
    pub max_bulk_bytes: u64,
    pub max_control_bytes: u64,
    pub max_realtime_bytes: u64,
}

impl Default for SchedulerLimits {
    fn default() -> Self {
        Self {
            max_tasks: 256,
            reserved_control_tasks: 16,
            reserved_realtime_tasks: 16,
            max_tasks_per_source: 128,
            max_tasks_per_principal: 32,
            max_bulk_parallel: 2,
            max_bulk_per_source: 2,
            max_bulk_per_principal: 1,
            max_control_parallel: 2,
            max_realtime_parallel: 2,
            max_bulk_bytes: 2 * 1_048_576,
            max_control_bytes: 65_536,
            max_realtime_bytes: 65_536,
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuantumLease {
    id: u64,
    task: ScheduledTransfer,
}

impl QuantumLease {
    #[must_use]
    pub fn task(&self) -> &ScheduledTransfer {
        &self.task
    }
}

#[derive(Default)]
struct SourceQueue {
    members: VecDeque<String>,
    lanes: BTreeMap<String, VecDeque<String>>,
}

pub struct FairTransferScheduler {
    limits: SchedulerLimits,
    tasks: BTreeMap<String, ScheduledTransfer>,
    bulk_sources: VecDeque<String>,
    bulk: BTreeMap<String, SourceQueue>,
    control: VecDeque<String>,
    realtime: VecDeque<String>,
    active: BTreeMap<u64, String>,
    next_lease: u64,
}

impl FairTransferScheduler {
    pub fn new(limits: SchedulerLimits) -> Result<Self, CoreError> {
        if [
            limits.max_tasks,
            limits.reserved_control_tasks,
            limits.reserved_realtime_tasks,
            limits.max_tasks_per_source,
            limits.max_tasks_per_principal,
            limits.max_bulk_parallel,
            limits.max_bulk_per_source,
            limits.max_bulk_per_principal,
            limits.max_control_parallel,
            limits.max_realtime_parallel,
        ]
        .contains(&0)
            || limits
                .reserved_control_tasks
                .checked_add(limits.reserved_realtime_tasks)
                .is_none_or(|reserved| reserved >= limits.max_tasks)
            || [
                limits.max_bulk_bytes,
                limits.max_control_bytes,
                limits.max_realtime_bytes,
            ]
            .contains(&0)
        {
            return Err(CoreError::InvalidContract);
        }
        Ok(Self {
            limits,
            tasks: BTreeMap::new(),
            bulk_sources: VecDeque::new(),
            bulk: BTreeMap::new(),
            control: VecDeque::new(),
            realtime: VecDeque::new(),
            active: BTreeMap::new(),
            next_lease: 1,
        })
    }

    pub fn enqueue(&mut self, task: ScheduledTransfer) -> Result<(), CoreError> {
        if [&task.transfer_id, &task.source_id, &task.principal_id]
            .iter()
            .any(|id| {
                id.is_empty()
                    || id.len() > 128
                    || !id.is_ascii()
                    || id.chars().any(char::is_whitespace)
            })
            || task.quantum_bytes == 0
        {
            return Err(CoreError::InvalidContract);
        }
        if self.tasks.contains_key(&task.transfer_id) {
            return Err(CoreError::Conflict);
        }
        if self.tasks.len() >= self.limits.max_tasks
            || self
                .tasks
                .values()
                .filter(|other| other.class == task.class)
                .count()
                >= match task.class {
                    TrafficClass::Control => self.limits.reserved_control_tasks,
                    TrafficClass::Realtime => self.limits.reserved_realtime_tasks,
                    TrafficClass::Bulk => {
                        self.limits.max_tasks
                            - self.limits.reserved_control_tasks
                            - self.limits.reserved_realtime_tasks
                    }
                }
            || self
                .tasks
                .values()
                .filter(|other| other.class == task.class && other.source_id == task.source_id)
                .count()
                >= self.limits.max_tasks_per_source
            || self
                .tasks
                .values()
                .filter(|other| {
                    other.class == task.class
                        && other.source_id == task.source_id
                        && other.principal_id == task.principal_id
                })
                .count()
                >= self.limits.max_tasks_per_principal
            || u64::from(task.quantum_bytes) > self.byte_budget(task.class)
        {
            return Err(CoreError::LimitExceeded);
        }
        self.queue(&task);
        self.tasks.insert(task.transfer_id.clone(), task);
        Ok(())
    }

    /// None means this class has no currently admissible quantum. Control and
    /// realtime do not acquire bulk permits or draw from its byte budget.
    pub fn admit(&mut self, class: TrafficClass) -> Result<Option<QuantumLease>, CoreError> {
        let next_lease = self
            .next_lease
            .checked_add(1)
            .ok_or(CoreError::LimitExceeded)?;
        let active_count = self
            .active
            .values()
            .filter(|id| self.tasks[*id].class == class)
            .count();
        let cap = match class {
            TrafficClass::Bulk => self.limits.max_bulk_parallel,
            TrafficClass::Control => self.limits.max_control_parallel,
            TrafficClass::Realtime => self.limits.max_realtime_parallel,
        };
        if active_count >= cap {
            return Ok(None);
        }
        let id = match class {
            TrafficClass::Bulk => self.pick_bulk(),
            TrafficClass::Control => self
                .control
                .front()
                .filter(|id| self.fits(&self.tasks[*id]))
                .cloned(),
            TrafficClass::Realtime => self
                .realtime
                .front()
                .filter(|id| self.fits(&self.tasks[*id]))
                .cloned(),
        };
        let Some(id) = id else {
            return Ok(None);
        };
        let lease_id = self.next_lease;
        self.next_lease = next_lease;
        match class {
            TrafficClass::Control => {
                self.control.pop_front();
            }
            TrafficClass::Realtime => {
                self.realtime.pop_front();
            }
            TrafficClass::Bulk => {}
        }
        self.active.insert(lease_id, id.clone());
        Ok(Some(QuantumLease {
            id: lease_id,
            task: self.tasks[&id].clone(),
        }))
    }

    pub fn release(&mut self, lease: QuantumLease, unfinished: bool) -> Result<(), CoreError> {
        if self.active.get(&lease.id) != Some(&lease.task.transfer_id)
            || self.tasks.get(&lease.task.transfer_id) != Some(&lease.task)
        {
            return Err(CoreError::Conflict);
        }
        self.active.remove(&lease.id);
        if unfinished {
            self.queue(&lease.task);
        } else {
            self.tasks.remove(&lease.task.transfer_id);
        }
        Ok(())
    }

    /// Withdraw a ready quantum which has not been leased. This is not a task
    /// cancellation decision; the host must check its durable task authority.
    pub fn withdraw_pending(&mut self, transfer_id: &str) -> Result<(), CoreError> {
        if self.active.values().any(|active| active == transfer_id) {
            return Err(CoreError::Conflict);
        }
        let task = self.tasks.get(transfer_id).ok_or(CoreError::Conflict)?.clone();
        match task.class {
            TrafficClass::Control => self.control.retain(|id| id != transfer_id),
            TrafficClass::Realtime => self.realtime.retain(|id| id != transfer_id),
            TrafficClass::Bulk => {
                let source = self.bulk.get_mut(&task.source_id).ok_or(CoreError::InvalidState)?;
                let lane = source.lanes.get_mut(&task.principal_id).ok_or(CoreError::InvalidState)?;
                lane.retain(|id| id != transfer_id);
                if lane.is_empty() {
                    source.lanes.remove(&task.principal_id);
                    source.members.retain(|id| id != &task.principal_id);
                }
                if source.lanes.is_empty() {
                    self.bulk.remove(&task.source_id);
                    self.bulk_sources.retain(|id| id != &task.source_id);
                }
            }
        }
        self.tasks.remove(transfer_id);
        Ok(())
    }

    #[must_use]
    pub fn pending_and_active(&self) -> usize {
        self.tasks.len()
    }
    #[must_use]
    pub fn in_flight_bytes(&self, class: TrafficClass) -> u64 {
        self.active
            .values()
            .map(|id| &self.tasks[id])
            .filter(|task| task.class == class)
            .map(|task| u64::from(task.quantum_bytes))
            .sum()
    }

    fn byte_budget(&self, class: TrafficClass) -> u64 {
        match class {
            TrafficClass::Bulk => self.limits.max_bulk_bytes,
            TrafficClass::Control => self.limits.max_control_bytes,
            TrafficClass::Realtime => self.limits.max_realtime_bytes,
        }
    }
    fn fits(&self, task: &ScheduledTransfer) -> bool {
        if self
            .in_flight_bytes(task.class)
            .checked_add(u64::from(task.quantum_bytes))
            .is_none_or(|bytes| bytes > self.byte_budget(task.class))
        {
            return false;
        }
        if task.class != TrafficClass::Bulk {
            return true;
        }
        let same_source = self
            .active
            .values()
            .map(|id| &self.tasks[id])
            .filter(|other| other.class == TrafficClass::Bulk && other.source_id == task.source_id)
            .collect::<Vec<_>>();
        same_source.len() < self.limits.max_bulk_per_source
            && same_source
                .iter()
                .filter(|other| other.principal_id == task.principal_id)
                .count()
                < self.limits.max_bulk_per_principal
    }
    fn queue(&mut self, task: &ScheduledTransfer) {
        match task.class {
            TrafficClass::Control => self.control.push_back(task.transfer_id.clone()),
            TrafficClass::Realtime => self.realtime.push_back(task.transfer_id.clone()),
            TrafficClass::Bulk => {
                if !self.bulk.contains_key(&task.source_id) {
                    self.bulk_sources.push_back(task.source_id.clone());
                }
                let source = self.bulk.entry(task.source_id.clone()).or_default();
                if !source.lanes.contains_key(&task.principal_id) {
                    source.members.push_back(task.principal_id.clone());
                }
                source
                    .lanes
                    .entry(task.principal_id.clone())
                    .or_default()
                    .push_back(task.transfer_id.clone());
            }
        }
    }
    fn pick_bulk(&mut self) -> Option<String> {
        for _ in 0..self.bulk_sources.len() {
            let source_id = self.bulk_sources.pop_front()?;
            let members = self.bulk[&source_id].members.len();
            let mut picked = None;
            for _ in 0..members {
                let principal = self.bulk.get_mut(&source_id)?.members.pop_front()?;
                let candidate = self.bulk[&source_id].lanes[&principal].front()?.clone();
                let fits = self.fits(&self.tasks[&candidate]);
                let source = self.bulk.get_mut(&source_id)?;
                if fits {
                    source.lanes.get_mut(&principal)?.pop_front();
                    picked = Some(candidate);
                }
                if source.lanes[&principal].is_empty() {
                    source.lanes.remove(&principal);
                } else {
                    source.members.push_back(principal);
                }
                if picked.is_some() {
                    break;
                }
            }
            if self.bulk[&source_id].members.is_empty() {
                self.bulk.remove(&source_id);
            } else {
                self.bulk_sources.push_back(source_id);
            }
            if picked.is_some() {
                return picked;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn task(id: &str, source: &str, member: &str, class: TrafficClass) -> ScheduledTransfer {
        ScheduledTransfer {
            transfer_id: id.into(),
            source_id: source.into(),
            principal_id: member.into(),
            class,
            quantum_bytes: 8,
        }
    }

    #[test]
    fn hierarchical_rotation_preserves_lane_fifo_and_yields_large_tasks() {
        let mut scheduler =
            FairTransferScheduler::new(SchedulerLimits::default()).expect("scheduler");
        for task in [
            task("a1", "a", "one", TrafficClass::Bulk),
            task("a2", "a", "one", TrafficClass::Bulk),
            task("a3", "a", "two", TrafficClass::Bulk),
            task("b1", "b", "one", TrafficClass::Bulk),
        ] {
            scheduler.enqueue(task).expect("enqueue");
        }
        let mut order = Vec::new();
        for _ in 0..8 {
            let lease = scheduler
                .admit(TrafficClass::Bulk)
                .expect("admit")
                .expect("lease");
            order.push(lease.task.transfer_id.clone());
            scheduler.release(lease, true).expect("yield");
        }
        assert_eq!(order, ["a1", "b1", "a3", "b1", "a2", "b1", "a3", "b1"]);
    }

    #[test]
    fn budgets_are_bounded_and_control_realtime_are_not_bulk() {
        let limits = SchedulerLimits {
            max_tasks: 5,
            reserved_control_tasks: 1,
            reserved_realtime_tasks: 1,
            max_tasks_per_principal: 2,
            max_bulk_bytes: 16,
            ..SchedulerLimits::default()
        };
        let mut scheduler = FairTransferScheduler::new(limits).expect("scheduler");
        for task in [
            task("one", "a", "one", TrafficClass::Bulk),
            task("two", "a", "two", TrafficClass::Bulk),
            task("ctrl", "a", "ctrl", TrafficClass::Control),
            task("event", "a", "event", TrafficClass::Realtime),
        ] {
            scheduler.enqueue(task).expect("enqueue");
        }
        let first = scheduler
            .admit(TrafficClass::Bulk)
            .expect("admit")
            .expect("first");
        let second = scheduler
            .admit(TrafficClass::Bulk)
            .expect("admit")
            .expect("second");
        assert_eq!(scheduler.in_flight_bytes(TrafficClass::Bulk), 16);
        assert!(
            scheduler
                .admit(TrafficClass::Bulk)
                .expect("blocked")
                .is_none()
        );
        assert!(
            scheduler
                .admit(TrafficClass::Control)
                .expect("control")
                .is_some()
        );
        assert!(
            scheduler
                .admit(TrafficClass::Realtime)
                .expect("realtime")
                .is_some()
        );
        scheduler.release(first.clone(), false).expect("finish");
        assert_eq!(scheduler.release(first, false), Err(CoreError::Conflict));
        scheduler.release(second, false).expect("finish");
        assert_eq!(scheduler.in_flight_bytes(TrafficClass::Bulk), 0);
    }

    #[test]
    fn task_flood_and_duplicate_identity_are_rejected() {
        let limits = SchedulerLimits {
            max_tasks_per_principal: 1,
            ..SchedulerLimits::default()
        };
        let mut scheduler = FairTransferScheduler::new(limits).expect("scheduler");
        scheduler
            .enqueue(task("one", "a", "one", TrafficClass::Bulk))
            .expect("enqueue");
        assert_eq!(
            scheduler.enqueue(task("one", "a", "two", TrafficClass::Bulk)),
            Err(CoreError::Conflict)
        );
        assert_eq!(
            scheduler.enqueue(task("two", "a", "one", TrafficClass::Bulk)),
            Err(CoreError::LimitExceeded)
        );
    }

    #[test]
    fn withdrawal_drops_only_ready_quantum_and_preserves_other_lane_order() {
        let mut scheduler = FairTransferScheduler::new(SchedulerLimits::default()).unwrap();
        for task in [
            task("a1", "a", "one", TrafficClass::Bulk),
            task("a2", "a", "one", TrafficClass::Bulk),
            task("b1", "b", "two", TrafficClass::Bulk),
        ] {
            scheduler.enqueue(task).unwrap();
        }
        scheduler.withdraw_pending("a1").unwrap();
        assert_eq!(scheduler.pending_and_active(), 2);
        let a = scheduler.admit(TrafficClass::Bulk).unwrap().unwrap();
        assert_eq!(a.task().transfer_id, "a2");
        assert_eq!(scheduler.withdraw_pending("a2"), Err(CoreError::Conflict));
        assert_eq!(scheduler.in_flight_bytes(TrafficClass::Bulk), 8);
        scheduler.withdraw_pending("b1").unwrap();
        scheduler.release(a, false).unwrap();
        assert_eq!(scheduler.pending_and_active(), 0);
        assert!(scheduler.admit(TrafficClass::Bulk).unwrap().is_none());
        for class in [TrafficClass::Control, TrafficClass::Realtime] {
            scheduler.enqueue(task("temporary", "a", "one", class)).unwrap();
            scheduler.withdraw_pending("temporary").unwrap();
            assert!(scheduler.admit(class).unwrap().is_none());
        }
    }

    #[test]
    fn bulk_task_slots_cannot_exhaust_control_or_realtime_reservations() {
        let limits = SchedulerLimits {
            max_tasks: 4,
            reserved_control_tasks: 1,
            reserved_realtime_tasks: 1,
            ..SchedulerLimits::default()
        };
        let mut scheduler = FairTransferScheduler::new(limits).expect("scheduler");
        scheduler
            .enqueue(task("one", "a", "one", TrafficClass::Bulk))
            .expect("bulk one");
        scheduler
            .enqueue(task("two", "a", "two", TrafficClass::Bulk))
            .expect("bulk two");
        assert_eq!(
            scheduler.enqueue(task("three", "a", "three", TrafficClass::Bulk)),
            Err(CoreError::LimitExceeded)
        );
        scheduler
            .enqueue(task("control", "a", "one", TrafficClass::Control))
            .expect("reserved control");
        scheduler
            .enqueue(task("realtime", "a", "one", TrafficClass::Realtime))
            .expect("reserved realtime");
        assert_eq!(scheduler.pending_and_active(), 4);
        assert!(
            scheduler
                .admit(TrafficClass::Control)
                .expect("control")
                .is_some()
        );
        assert!(
            scheduler
                .admit(TrafficClass::Realtime)
                .expect("realtime")
                .is_some()
        );
    }

    #[test]
    fn exhausted_lease_id_does_not_remove_a_queued_task() {
        let mut scheduler =
            FairTransferScheduler::new(SchedulerLimits::default()).expect("scheduler");
        scheduler
            .enqueue(task("one", "a", "one", TrafficClass::Bulk))
            .expect("enqueue");
        scheduler.next_lease = u64::MAX;
        assert!(matches!(
            scheduler.admit(TrafficClass::Bulk),
            Err(CoreError::LimitExceeded)
        ));
        scheduler.next_lease = 1;
        assert_eq!(
            scheduler
                .admit(TrafficClass::Bulk)
                .expect("admit")
                .expect("lease")
                .task()
                .transfer_id,
            "one"
        );
    }
}
