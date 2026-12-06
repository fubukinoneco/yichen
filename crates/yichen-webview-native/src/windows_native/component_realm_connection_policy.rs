use std::{cell::RefCell, rc::Rc};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2_2, ICoreWebView2Controller,
};
use webview2_com::{ExecuteScriptCompletedHandler, take_pwstr};
use windows::core::{HSTRING, Interface, PWSTR};

use crate::NativeWebviewError;

const DOCUMENT_SOURCE: &str = "http://component.localhost/view";
const ENFORCED: &str = "yichen.component.connection-policy.v1:enforced";
const UNSUPPORTED: &str = "yichen.component.connection-policy.v1:unsupported";
// A partial feature assertion must not admit author code. Each exact selected
// engine must pass the real transport matrix before release acceptance.
const QUALIFIED_RUNTIME_VERSIONS: &[(&str, &str)] = &[
    ("system_registered", "157.0.4341.24 beta"),
    ("bundled_preview", "157.0.4341.24"),
    ("fixed_version", "157.0.4341.60"),
];

// The deliberately invalid scheme cannot designate an ICE endpoint. Enforced
// Connection-Allowlists filter it before URL parsing; an unprotected context
// must throw SyntaxError. Do not create an offer, pool candidates or dial here.
const ASSERTION: &str = r#"(() => {
  'use strict';
  if (location.href !== 'http://component.localhost/view' || window !== window.top ||
      document.readyState !== 'complete' || document.scripts.length !== 0 ||
      document.styleSheets.length !== 0 || !document.getElementById('root') ||
      document.getElementById('root').childNodes.length !== 0) return null;
  let connection;
  try {
    connection = new RTCPeerConnection({
      iceServers: [{urls: 'invalid-component-realm-policy:'}], iceCandidatePoolSize: 0
    });
    const servers = connection.getConfiguration().iceServers;
    return Array.isArray(servers) && servers.length === 0
      ? 'yichen.component.connection-policy.v1:enforced' : null;
  } catch (error) {
    return error instanceof DOMException && error.name === 'SyntaxError'
      ? 'yichen.component.connection-policy.v1:unsupported' : null;
  } finally {
    if (connection) connection.close();
  }
})()"#;

/// An exact engine observation from one native controller and source.
/// This receipt is not installation authority or proof of every network path.
pub struct ComponentRealmConnectionPolicyVerified {
    controller: ICoreWebView2Controller,
}

impl ComponentRealmConnectionPolicyVerified {
    pub fn belongs_to(&self, controller: &ICoreWebView2Controller) -> bool {
        self.controller.as_raw() == controller.as_raw()
    }
}

/// Run only in the fixed, loaded, author-free document. The author cannot choose
/// the script, source, result receiver or target. The owner must additionally
/// qualify its current session and consume the receipt only once.
pub fn verify_component_realm_connection_policy(
    controller: &ICoreWebView2Controller,
    completion: impl FnOnce(Result<ComponentRealmConnectionPolicyVerified, NativeWebviewError>)
    + 'static,
) -> Result<(), NativeWebviewError> {
    let core = unsafe { controller.CoreWebView2() }
        .map_err(|_| NativeWebviewError::ComponentRealmNetworkIsolationFailed)?;
    if !is_exact_document(&core) {
        return Err(NativeWebviewError::ComponentRealmNetworkIsolationFailed);
    }
    if !has_qualified_runtime(&core) {
        return Err(NativeWebviewError::ComponentRealmConnectionPolicyUnsupported);
    }
    let original_controller = controller.clone();
    let original_core = core.clone();
    let completion = Rc::new(RefCell::new(Some(completion)));
    let completed_callback = Rc::clone(&completion);
    let completed = ExecuteScriptCompletedHandler::create(Box::new(move |status, body| {
        let result = if status.is_ok() && is_exact_document(&original_core) {
            match exact_observation(&body) {
                Some(true) => Ok(ComponentRealmConnectionPolicyVerified {
                    controller: original_controller,
                }),
                Some(false) => Err(NativeWebviewError::ComponentRealmConnectionPolicyUnsupported),
                None => Err(NativeWebviewError::ComponentRealmNetworkIsolationFailed),
            }
        } else {
            Err(NativeWebviewError::ComponentRealmNetworkIsolationFailed)
        };
        let finished = completed_callback.borrow_mut().take();
        if let Some(completion) = finished {
            completion(result);
        }
        Ok(())
    }));
    let started = unsafe { core.ExecuteScript(&HSTRING::from(ASSERTION), &completed) };
    if started.is_err() {
        let finished = completion.borrow_mut().take();
        if let Some(completion) = finished {
            completion(Err(
                NativeWebviewError::ComponentRealmNetworkIsolationFailed,
            ));
        }
        return Err(NativeWebviewError::ComponentRealmNetworkIsolationFailed);
    }
    Ok(())
}

fn is_exact_document(core: &ICoreWebView2) -> bool {
    let mut source = PWSTR::null();
    let status = unsafe { core.Source(&mut source) };
    let source = take_pwstr(source);
    status.is_ok() && source == DOCUMENT_SOURCE
}

fn has_qualified_runtime(core: &ICoreWebView2) -> bool {
    let Ok(core) = core.cast::<ICoreWebView2_2>() else {
        return false;
    };
    // The environment belongs to this controller; neither page claims nor the
    // installed-version registry can establish the engine actually in use.
    let Ok(environment) = (unsafe { core.Environment() }) else {
        return false;
    };
    let mut version = PWSTR::null();
    let status = unsafe { environment.BrowserVersionString(&mut version) };
    let version = if version.is_null() {
        String::new()
    } else {
        take_pwstr(version)
    };
    status.is_ok() && qualified_runtime_version(&version)
}

fn qualified_runtime_version(version: &str) -> bool {
    let Ok((mode, selected)) = crate::runtime::selection_policy() else {
        return false;
    };
    qualified_runtime(&mode, &selected, version)
}

fn qualified_runtime(mode: &str, selected: &str, version: &str) -> bool {
    let observed = if mode == "system_registered" {
        version.split_once(' ').map_or(version, |(numeric, _)| numeric)
    } else {
        version
    };
    observed == selected && QUALIFIED_RUNTIME_VERSIONS.contains(&(mode, version))
}

fn exact_observation(body: &str) -> Option<bool> {
    if body.len() > 512 {
        return None;
    }
    let Ok(serde_json::Value::String(value)) = serde_json::from_str(body) else {
        return None;
    };
    match value.as_str() {
        ENFORCED => Some(true),
        UNSUPPORTED => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_assertion_accepts_only_the_exact_native_engine_result() {
        assert_eq!(exact_observation(&format!("\"{ENFORCED}\"")), Some(true));
        assert_eq!(
            exact_observation(&format!("\"{UNSUPPORTED}\"")),
            Some(false)
        );
        for body in [
            "null",
            "true",
            "{}",
            r#"{"enforced":true}"#,
            r#"["yichen.component.connection-policy.v1:enforced"]"#,
            r#""yichen.component.connection-policy.v1:enforced-extra""#,
            r#""yichen.component.connection-policy.v1:enforced" {}"#,
            r#""yichen.component.connection-policy.v1:enforced\n""#,
        ] {
            assert_eq!(exact_observation(body), None, "{body}");
        }
    }

    #[test]
    fn support_assertion_cannot_specify_a_dialable_endpoint_or_start_ice() {
        assert!(ASSERTION.contains("urls: 'invalid-component-realm-policy:'"));
        assert!(ASSERTION.contains("iceCandidatePoolSize: 0"));
        assert!(ASSERTION.contains("connection.close()"));
        assert!(ASSERTION.contains("document.scripts.length !== 0"));
        for forbidden in [
            "stun:",
            "turn:",
            "turns:",
            "createOffer",
            "setLocalDescription",
            "setRemoteDescription",
            "addIceCandidate",
            "createDataChannel",
            "fetch(",
        ] {
            assert!(!ASSERTION.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn unqualified_engines_cannot_admit_author_code() {
        let (mode, selected) = crate::runtime::selection_policy().unwrap();
        assert_eq!(mode, "fixed_version");
        assert_eq!(selected, "157.0.4341.60");
        assert!(qualified_runtime_version(&selected));
        for version in [
            "120.0.0.1",
            "157.0.4341.16",
            "157.0.4341.16 beta",
            "157.0.4341.15",
            "157.0.4341.17",
            "157.0.4341.23",
            "157.0.4341.25",
            "157.0.4341.24 beta",
            "157.0.4341.24 dev",
            "157.0.4341.24 canary",
            "157.0.4341.24 extra",
            "157.0.4341.24",
            "157.0.4341.59",
            "157.0.4341.60 beta",
            "157.0.4341.61",
            "158.0.0.0",
            "157.0.4341.16 dev",
            "157.0.4341.16 canary",
            "157.0.4341.16 beta extra",
            "",
            "0.00.00",
        ] {
            assert!(!qualified_runtime_version(version), "{version}");
        }
        for mode in ["system_registered", "bundled_preview", "unknown"] {
            assert!(!qualified_runtime(mode, &selected, &selected), "{mode}");
        }
        assert!(qualified_runtime("bundled_preview", "157.0.4341.24", "157.0.4341.24"));
        assert!(!qualified_runtime("bundled_preview", "157.0.4341.60", "157.0.4341.24"));
        assert!(qualified_runtime("system_registered", "157.0.4341.24", "157.0.4341.24 beta"));
    }
}
