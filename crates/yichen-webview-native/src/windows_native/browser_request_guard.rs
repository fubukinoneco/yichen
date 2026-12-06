use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER, ICoreWebView2_22,
    ICoreWebView2Controller, ICoreWebView2Environment, ICoreWebView2WebResourceRequestedEventArgs2,
};
use webview2_com::{WebResourceRequestedEventHandler, take_pwstr};
use windows::core::{HSTRING, Interface, PWSTR};

use super::NativeWebviewError;

/// Installs the Windows request fence used by manual and BrowserService surfaces.
/// Policy remains in the browser module; this boundary only observes WebView2
/// requests and replaces denied ones with a closed 403 response.
pub fn install_web_resource_request_guard(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
    permits_uri: impl Fn(&str) -> bool + Send + Sync + 'static,
    permits_worker_uri: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Result<(), NativeWebviewError> {
    let core = unsafe { controller.CoreWebView2() }
        .map_err(|_| NativeWebviewError::RequestGuardInstallFailed)?;
    // Older filters omit some cross-origin frame/worker requests. Fail closed
    // when the runtime cannot install the source-aware (1.0.2365.46+) boundary.
    let source_aware_core = core
        .cast::<ICoreWebView2_22>()
        .map_err(|_| NativeWebviewError::RequestGuardInstallFailed)?;
    for pattern in ["http://*/*", "https://*/*"] {
        unsafe {
            source_aware_core.AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from(pattern),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )
        }
        .map_err(|_| NativeWebviewError::RequestGuardInstallFailed)?;
    }

    let environment = environment.clone();
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let permitted = (|| {
            let request = unsafe { args.Request() }.ok()?;
            let mut raw_uri = PWSTR::null();
            unsafe { request.Uri(&mut raw_uri) }.ok()?;
            let uri = take_pwstr(raw_uri);
            let source_args = args
                .cast::<ICoreWebView2WebResourceRequestedEventArgs2>()
                .ok()?;
            let mut source = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL;
            unsafe { source_args.RequestedSourceKind(&mut source) }.ok()?;
            // Shared/service worker events are broadcast across views in the
            // environment; they cannot safely use a particular page's grant.
            Some(permitted_for_source(
                source,
                &uri,
                &permits_uri,
                &permits_worker_uri,
            ))
        })()
        .unwrap_or(false);
        if permitted {
            return Ok(());
        }

        let reason = HSTRING::from("Forbidden");
        let headers = HSTRING::from("Content-Length: 0\r\nCache-Control: no-store\r\n");
        let response =
            unsafe { environment.CreateWebResourceResponse(None, 403, &reason, &headers) }?;
        unsafe { args.SetResponse(&response) }
    }));
    let mut token = 0_i64;
    unsafe { core.add_WebResourceRequested(&handler, &mut token) }
        .map_err(|_| NativeWebviewError::RequestGuardInstallFailed)
}

fn permitted_for_source(
    source: COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS,
    uri: &str,
    permits_document: &impl Fn(&str) -> bool,
    permits_worker: &impl Fn(&str) -> bool,
) -> bool {
    if source == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT {
        permits_document(uri)
    } else if source == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER
        || source == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER
    {
        permits_worker(uri)
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_worker_requests_do_not_take_a_different_views_origin_grant() {
        let page_grant = |uri: &str| uri.starts_with("https://page.example/");
        let financial_gate = |uri: &str| uri == "https://merchant.example/catalog";
        let merchant = "https://merchant.example/catalog";
        assert!(!permitted_for_source(
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
            merchant,
            &page_grant,
            &financial_gate
        ));
        for source in [
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER,
        ] {
            assert!(permitted_for_source(
                source,
                merchant,
                &page_grant,
                &financial_gate
            ));
            assert!(!permitted_for_source(
                source,
                "https://open.alipay.com/",
                &page_grant,
                &financial_gate
            ));
        }
        assert!(!permitted_for_source(
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            merchant,
            &page_grant,
            &financial_gate
        ));
    }
}
