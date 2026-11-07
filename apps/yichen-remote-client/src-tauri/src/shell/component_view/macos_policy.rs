use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const URL: &str = "component://localhost/view";
pub(crate) const CSP: &str = concat!(
    "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; ",
    "img-src data: blob:; media-src data: blob: yichen-media://localhost; font-src 'self'; connect-src 'none'; ",
    "frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; ",
    "worker-src 'none'; sandbox allow-scripts allow-same-origin"
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AssetRoute {
    Document,
    Script,
    Style,
}

// The caller passes fields from Wry's parsed URI, not a renderer-supplied origin.
pub(crate) fn asset_route(
    method: &str,
    scheme: Option<&str>,
    authority: Option<&str>,
    path: &str,
    query: Option<&str>,
    empty_body: bool,
) -> Option<AssetRoute> {
    if method != "GET"
        || scheme != Some("component")
        || authority != Some("localhost")
        || query.is_some()
        || !empty_body
    {
        return None;
    }
    match path {
        "/view" => Some(AssetRoute::Document),
        "/author.js" => Some(AssetRoute::Script),
        "/author.css" => Some(AssetRoute::Style),
        _ => None,
    }
}

pub(crate) struct InitialNavigation(AtomicBool);

impl InitialNavigation {
    pub(crate) fn new() -> Self {
        Self(AtomicBool::new(true))
    }

    pub(crate) fn allows(&self, url: &str) -> bool {
        // A refused initial navigation cannot leave a reusable realm allowance.
        self.0.swap(false, Ordering::AcqRel) && url == URL
    }
}

pub(crate) fn drop_native_resources<V, C>(view: &mut Option<V>, context: &mut Option<C>) {
    drop(view.take());
    drop(context.take());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

    #[test]
    fn only_the_three_exact_bundled_assets_are_served() {
        for (path, expected) in [
            ("/view", AssetRoute::Document),
            ("/author.js", AssetRoute::Script),
            ("/author.css", AssetRoute::Style),
        ] {
            assert_eq!(
                asset_route(
                    "GET",
                    Some("component"),
                    Some("localhost"),
                    path,
                    None,
                    true
                ),
                Some(expected)
            );
        }
        for path in [
            "/",
            "/view/",
            "/../author.js",
            "/%61uthor.js",
            "/unknown",
            "/author.js/",
        ] {
            assert_eq!(
                asset_route(
                    "GET",
                    Some("component"),
                    Some("localhost"),
                    path,
                    None,
                    true
                ),
                None
            );
        }
    }

    #[test]
    fn windows_alias_ports_credentials_and_foreign_schemes_never_become_mac_assets() {
        for scheme in [
            None,
            Some("http"),
            Some("https"),
            Some("tauri"),
            Some("file"),
        ] {
            assert_eq!(
                asset_route("GET", scheme, Some("localhost"), "/view", None, true),
                None
            );
        }
        for authority in [
            None,
            Some("component.localhost"),
            Some("localhost:80"),
            Some("user@localhost"),
            Some("localhost.example"),
            Some("127.0.0.1"),
        ] {
            assert_eq!(
                asset_route("GET", Some("component"), authority, "/view", None, true),
                None
            );
        }
    }

    #[test]
    fn asset_requests_are_empty_gets_without_query_state() {
        for method in ["POST", "HEAD", "PUT", "OPTIONS", "get"] {
            assert_eq!(
                asset_route(
                    method,
                    Some("component"),
                    Some("localhost"),
                    "/view",
                    None,
                    true
                ),
                None
            );
        }
        for query in [Some(""), Some("port=foreign"), Some("download")] {
            assert_eq!(
                asset_route(
                    "GET",
                    Some("component"),
                    Some("localhost"),
                    "/view",
                    query,
                    true
                ),
                None
            );
        }
        assert_eq!(
            asset_route(
                "GET",
                Some("component"),
                Some("localhost"),
                "/view",
                None,
                false
            ),
            None
        );
    }

    #[test]
    fn one_exact_initial_navigation_cannot_reload_or_replace_a_realm() {
        let navigation = InitialNavigation::new();
        assert!(navigation.allows(URL));
        assert!(!navigation.allows(URL));
        for url in [
            "http://component.localhost/view",
            "component://localhost/view?again",
            "component://localhost/view#again",
            "component://localhost/author.js",
            "component://user@localhost/view",
            "https://example.invalid/",
            "about:blank",
        ] {
            let navigation = InitialNavigation::new();
            assert!(!navigation.allows(url));
            assert!(!navigation.allows(URL));
        }
    }

    #[test]
    fn response_sandbox_preserves_scripts_and_origin_without_download_or_popup_allowances() {
        let directives = CSP
            .split(';')
            .map(|directive| {
                let (name, value) = directive.trim().split_once(' ').unwrap();
                (name, value)
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(directives.len(), 13);
        assert_eq!(directives["sandbox"], "allow-scripts allow-same-origin");
        assert_eq!(directives["script-src"], "'self'");
        assert_eq!(directives["style-src"], "'self' 'unsafe-inline'");
        assert_eq!(directives["img-src"], "data: blob:");
        assert_eq!(directives["media-src"], "data: blob: yichen-media://localhost");
        assert_eq!(directives["font-src"], "'self'");
        for name in [
            "default-src",
            "connect-src",
            "frame-src",
            "object-src",
            "base-uri",
            "form-action",
            "worker-src",
        ] {
            assert_eq!(directives[name], "'none'");
        }
        for forbidden in [
            "allow-downloads",
            "allow-popups",
            "allow-top-navigation",
            "'unsafe-eval'",
            "http:",
            "https:",
        ] {
            assert!(!CSP.contains(forbidden));
        }
    }

    #[test]
    fn the_production_teardown_drops_view_before_context_and_only_once() {
        struct Probe(&'static str, Rc<RefCell<Vec<&'static str>>>);
        impl Drop for Probe {
            fn drop(&mut self) {
                self.1.borrow_mut().push(self.0);
            }
        }
        let observed = Rc::new(RefCell::new(Vec::new()));
        let mut view = Some(Probe("view", observed.clone()));
        let mut context = Some(Probe("context", observed.clone()));
        drop_native_resources(&mut view, &mut context);
        assert_eq!(&*observed.borrow(), &["view", "context"]);
        assert!(view.is_none() && context.is_none());
        drop_native_resources(&mut view, &mut context);
        assert_eq!(&*observed.borrow(), &["view", "context"]);
    }
}
