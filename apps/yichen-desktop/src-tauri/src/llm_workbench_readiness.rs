#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ManagedReadiness {
    pub person_id: String,
    pub manager_instance_ref: String,
    pub process_id: Option<u32>,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadinessEdge {
    pub state: ManagedReadiness,
    pub revision: u64,
    pub generation: u64,
}

#[derive(Default)]
pub(crate) struct ReadinessEdges {
    current: Option<ManagedReadiness>,
    revision: u64,
    generation: u64,
}

impl ReadinessEdges {
    pub fn observe(&mut self, state: Option<ManagedReadiness>) -> Option<ReadinessEdge> {
        let next = state.or_else(|| {
            self.current.clone().map(|mut previous| {
                previous.available = false;
                previous.process_id = None;
                previous
            })
        })?;
        if self.current.as_ref() == Some(&next) {
            return None;
        }
        if next.available
            && self.current.as_ref().is_none_or(|previous| {
                previous.person_id != next.person_id
                    || previous.manager_instance_ref != next.manager_instance_ref
                    || previous.process_id != next.process_id
                    || !previous.available
            })
        {
            self.generation += 1;
        }
        self.revision += 1;
        self.current = Some(next.clone());
        Some(ReadinessEdge {
            state: next,
            revision: self.revision,
            generation: self.generation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(person: &str, manager: &str, pid: u32) -> ManagedReadiness {
        ManagedReadiness {
            person_id: person.into(),
            manager_instance_ref: manager.into(),
            process_id: Some(pid),
            available: true,
        }
    }

    #[test]
    fn managed_readiness_emits_only_owner_or_process_edges() {
        let mut edges = ReadinessEdges::default();
        assert!(edges.observe(None).is_none());
        let first = edges
            .observe(Some(running("person-a", "manager-a", 11)))
            .unwrap();
        assert_eq!((first.revision, first.generation), (1, 1));
        for _ in 0..100 {
            assert!(
                edges
                    .observe(Some(running("person-a", "manager-a", 11)))
                    .is_none()
            );
        }
        let stopped = edges.observe(None).unwrap();
        assert!(!stopped.state.available);
        assert_eq!((stopped.revision, stopped.generation), (2, 1));
        assert!(edges.observe(None).is_none());
        let restarted = edges
            .observe(Some(running("person-a", "manager-a", 12)))
            .unwrap();
        assert_eq!((restarted.revision, restarted.generation), (3, 2));
        let replacement = edges
            .observe(Some(running("person-a", "manager-b", 12)))
            .unwrap();
        assert_eq!((replacement.revision, replacement.generation), (4, 3));
        let other_source = edges
            .observe(Some(running("person-b", "manager-c", 13)))
            .unwrap();
        assert_eq!((other_source.revision, other_source.generation), (5, 4));
    }

    #[test]
    fn preparing_is_not_ready_and_failed_start_does_not_invent_a_generation() {
        let mut edges = ReadinessEdges::default();
        let preparing = ManagedReadiness {
            available: false,
            ..running("person-a", "manager-a", 11)
        };
        let first = edges.observe(Some(preparing.clone())).unwrap();
        assert_eq!((first.revision, first.generation), (1, 0));
        assert!(!first.state.available);
        assert!(edges.observe(Some(preparing)).is_none());
        let ready = edges
            .observe(Some(running("person-a", "manager-a", 11)))
            .unwrap();
        assert_eq!((ready.revision, ready.generation), (2, 1));
    }
}
