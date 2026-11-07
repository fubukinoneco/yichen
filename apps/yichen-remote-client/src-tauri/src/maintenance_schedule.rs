use std::collections::{BTreeMap, BTreeSet};

const INTERVAL_MS: u64 = 60_000;
const MAX_IN_FLIGHT: usize = 4;

struct Due { revision: String, next_ms: u64, in_flight: bool }
#[derive(Default)]
pub(super) struct Schedule { due: BTreeMap<String, Due>, last_selected: String }

impl Schedule {
    pub fn select(&mut self, now_ms: u64, sources: &[(String, String)], actual_available: usize) -> Vec<(String, String)> {
        let current: BTreeSet<_> = sources.iter().map(|(id, revision)| (id.as_str(), revision.as_str())).collect();
        self.due.retain(|id, due| current.contains(&(id.as_str(), due.revision.as_str())));
        for (id, revision) in sources {
            self.due.entry(id.clone()).or_insert_with(|| Due { revision: revision.clone(), next_ms: now_ms, in_flight: false });
        }
        let available = actual_available.min(MAX_IN_FLIGHT.saturating_sub(self.due.values().filter(|due| due.in_flight).count()));
        let mut candidates = self.due.iter().filter(|(_, due)| !due.in_flight && due.next_ms <= now_ms)
            .map(|(id, due)| (due.next_ms, id <= &self.last_selected, id.clone(), due.revision.clone())).collect::<Vec<_>>();
        candidates.sort();
        candidates.into_iter().take(available).map(|(_, _, id, revision)| {
            if let Some(due) = self.due.get_mut(&id) { due.in_flight = true; }
            self.last_selected = id.clone();
            (id, revision)
        }).collect()
    }

    pub fn complete(&mut self, id: &str, revision: &str, now_ms: u64) {
        if let Some(due) = self.due.get_mut(id) && due.revision == revision {
            due.in_flight = false;
            due.next_ms = now_ms.saturating_add(INTERVAL_MS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_source_has_its_own_due_and_a_slow_or_forgotten_source_does_not_starve_others() {
        let sources = (0..128).map(|id| (format!("{id:03}"), format!("r{id}"))).collect::<Vec<_>>();
        let mut schedule = Schedule::default();
        let mut visited = BTreeSet::new();
        for tick in 0..43 {
            let now = tick * 500;
            for (id, revision) in schedule.select(now, &sources, 4) {
                visited.insert(id.clone());
                if id != "000" { schedule.complete(&id, &revision, now); }
            }
        }
        assert_eq!(visited.len(), 128);
        assert!(schedule.select(59_000, &sources, 4).is_empty());
        let after_forget = sources.iter().filter(|(id, _)| id != "000").cloned().collect::<Vec<_>>();
        schedule.select(60_000, &after_forget, 4);
        schedule.complete("000", "r0", 60_000);
        assert!(!schedule.due.contains_key("000"));
        let replacement = vec![("000".into(), "new-revision".into())];
        assert_eq!(schedule.select(60_500, &replacement, 4), replacement);
        schedule.complete("000", "r0", 61_000);
        assert!(schedule.due["000"].in_flight);
    }

    #[test]
    fn bounded_network_work_services_all_128_sources_without_a_four_source_product_limit() {
        let sources = (0..128).map(|id| (format!("{id:03}"), format!("r{id}"))).collect::<Vec<_>>();
        let mut schedule = Schedule::default();
        let mut active: Vec<(String, String, u64)> = Vec::new();
        let mut visited = BTreeSet::new();
        // A pure scheduler/network-only bound: no claim about non-interruptible OS calls.
        for tick in 0..=2_040 {
            let now = tick * 500;
            let mut index = 0;
            while index < active.len() {
                if active[index].2 <= now {
                    let (id, revision, _) = active.swap_remove(index);
                    schedule.complete(&id, &revision, now);
                } else { index += 1; }
            }
            for (id, revision) in schedule.select(now, &sources, 4 - active.len()) {
                visited.insert(id.clone());
                active.push((id, revision, now + 30_000));
            }
            assert!(active.len() <= 4);
            if visited.len() == sources.len() { break; }
        }
        assert_eq!(visited.len(), 128, "every source selected within the 17-minute network-only bound");
    }
}
