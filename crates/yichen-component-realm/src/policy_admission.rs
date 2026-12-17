use std::sync::atomic::{AtomicU8, Ordering};

use crate::{PAGE_URL, RealmAssets, assets::scoped_media_request};

const DOCUMENT: u8 = 0;
const CHECKING: u8 = 1;
const AUTHOR: u8 = 2;
const RETIRED: u8 = 3;

pub(crate) struct PolicyAdmission(AtomicU8);

impl PolicyAdmission {
    pub(crate) fn new() -> Self {
        Self(AtomicU8::new(DOCUMENT))
    }

    pub(crate) fn begin_check(&self) -> bool {
        self.0
            .compare_exchange(DOCUMENT, CHECKING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub(crate) fn admit_author(&self, same_controller: bool, current_owner: bool) -> bool {
        if !same_controller || !current_owner {
            self.retire();
            return false;
        }
        self.0
            .compare_exchange(CHECKING, AUTHOR, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub(crate) fn author_allowed(&self) -> bool {
        self.0.load(Ordering::Acquire) == AUTHOR
    }

    #[cfg(windows)]
    pub(crate) fn retired(&self) -> bool {
        self.0.load(Ordering::Acquire) == RETIRED
    }

    pub(crate) fn permits_request(
        &self,
        assets: &RealmAssets,
        scoped_media: bool,
        method: &str,
        uri: &str,
    ) -> bool {
        let state = self.0.load(Ordering::Acquire);
        state != RETIRED
            && ((uri == PAGE_URL && assets.permits_request(method, uri))
                || (state == AUTHOR
                    && (assets.permits_request(method, uri)
                        || (scoped_media && scoped_media_request(method, uri)))))
    }

    pub(crate) fn retire(&self) {
        self.0.store(RETIRED, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, sync::Arc};

    #[test]
    fn connection_policy_requires_the_original_pending_native_check_to_release_assets() {
        let admission = PolicyAdmission::new();
        assert!(!admission.author_allowed());
        assert!(!admission.admit_author(true, true));
        assert!(admission.begin_check());
        assert!(!admission.begin_check());
        assert!(admission.admit_author(true, true));
        assert!(admission.author_allowed());
        assert!(!admission.admit_author(true, true));
    }

    #[test]
    fn connection_policy_rejects_wrong_owner_controller_and_late_completion() {
        for (same_controller, current_owner) in [(false, true), (true, false), (false, false)] {
            let admission = PolicyAdmission::new();
            assert!(admission.begin_check());
            assert!(!admission.admit_author(same_controller, current_owner));
            assert!(!admission.author_allowed());
            assert!(!admission.admit_author(true, true));
            assert!(!admission.begin_check());
        }
        let admission = PolicyAdmission::new();
        assert!(admission.begin_check());
        admission.retire();
        assert!(!admission.admit_author(true, true));
        assert!(!admission.author_allowed());
    }

    #[test]
    fn normal_realm_withholds_author_assets_and_original_media_until_native_admission() {
        let assets = RealmAssets::new(
            Arc::from(&b"fixture"[..]),
            Arc::from(&b""[..]),
            BTreeMap::new(),
        )
        .expect("fixed assets");
        let admission = PolicyAdmission::new();
        let script = "http://component.localhost/author.js";
        let media = "http://yichen-media.localhost/opaque:source-1";
        assert!(admission.permits_request(&assets, true, "GET", PAGE_URL));
        assert!(!admission.permits_request(&assets, true, "GET", script));
        assert!(!admission.permits_request(&assets, true, "GET", media));
        assert!(admission.begin_check());
        assert!(!admission.permits_request(&assets, true, "GET", script));
        assert!(admission.admit_author(true, true));
        assert!(admission.permits_request(&assets, true, "GET", script));
        assert!(admission.permits_request(&assets, true, "HEAD", media));
        assert!(!admission.permits_request(&assets, false, "GET", media));
        assert!(!admission.permits_request(&assets, true, "POST", media));
        assert!(!admission.permits_request(
            &assets,
            true,
            "GET",
            "http://yichen-media.localhost/a/b"
        ));
        assert!(!admission.permits_request(&assets, true, "GET", "http://127.0.0.1:1/"));
        admission.retire();
        for uri in [PAGE_URL, script, media] {
            assert!(!admission.permits_request(&assets, true, "GET", uri));
        }
    }

    #[test]
    fn normal_realm_instances_cannot_release_or_reopen_each_others_assets() {
        let assets = RealmAssets::new(
            Arc::from(&b"fixture"[..]),
            Arc::from(&b""[..]),
            BTreeMap::new(),
        )
        .expect("fixed assets");
        let first = PolicyAdmission::new();
        let second = PolicyAdmission::new();
        assert!(first.begin_check());
        assert!(first.admit_author(true, true));
        let script = "http://component.localhost/author.js";
        assert!(first.permits_request(&assets, false, "GET", script));
        assert!(!second.permits_request(&assets, false, "GET", script));
        assert!(second.begin_check());
        second.retire();
        assert!(!second.admit_author(true, true));
        assert!(first.author_allowed());
        assert!(!second.permits_request(&assets, false, "GET", script));
    }
}
