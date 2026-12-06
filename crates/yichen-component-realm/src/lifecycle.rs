use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealmRetirement {
    DisplayDropped,
    OwnerChanged,
    NavigationDenied,
    ProcessFailed,
    RendererUnresponsive,
    NetworkIsolationFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealmPreparationState {
    Pending,
    Ready,
    Failed,
}

/// A display lease only. It neither cancels nor resumes any business task.
pub struct RealmDisplayLifecycle {
    first_navigation_available: AtomicBool,
    retired: AtomicBool,
}

impl Default for RealmDisplayLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl RealmDisplayLifecycle {
    pub fn new() -> Self {
        Self {
            first_navigation_available: AtomicBool::new(true),
            retired: AtomicBool::new(false),
        }
    }

    pub fn admit_navigation(&self, is_exact_initial_page: bool) -> bool {
        !self.is_retired()
            && is_exact_initial_page
            && self
                .first_navigation_available
                .swap(false, Ordering::AcqRel)
    }

    pub fn retire(&self) -> bool {
        !self.retired.swap(true, Ordering::AcqRel)
    }

    pub fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_load_is_exactly_once_and_reloads_do_not_reuse_authority() {
        let lifecycle = RealmDisplayLifecycle::new();
        assert!(!lifecycle.admit_navigation(false));
        assert!(lifecycle.admit_navigation(true));
        assert!(!lifecycle.admit_navigation(true));
        assert!(lifecycle.retire());
        assert!(!lifecycle.retire());
        assert!(!lifecycle.admit_navigation(true));
    }

    #[test]
    fn instances_have_independent_display_leases() {
        let first = RealmDisplayLifecycle::new();
        let second = RealmDisplayLifecycle::new();
        assert!(first.admit_navigation(true));
        first.retire();
        assert!(second.admit_navigation(true));
        assert!(!second.is_retired());
    }
}
