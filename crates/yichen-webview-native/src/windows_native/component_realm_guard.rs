use std::sync::Arc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT, ICoreWebView2_5, ICoreWebView2_10,
    ICoreWebView2_18, ICoreWebView2_22, ICoreWebView2Controller, ICoreWebView2Controller4,
    ICoreWebView2Environment, ICoreWebView2PermissionRequestedEventArgs2, ICoreWebView2Settings3,
    ICoreWebView2Settings4, ICoreWebView2WebResourceRequestedEventArgs2,
};
use webview2_com::{
    BasicAuthenticationRequestedEventHandler, ClientCertificateRequestedEventHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationStartingEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, SourceChangedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::core::{HSTRING, Interface, PWSTR};

use crate::{ComponentRealmEvent, NativeWebviewError};

/// Install before the first author navigation. Missing runtime interfaces fail closed.
/// This request boundary covers browser resource requests, not arbitrary OS traffic.
pub fn install_component_realm_guard(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
    exact_document_source: &'static str,
    permits_request: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    lifecycle: impl Fn(ComponentRealmEvent) + Send + Sync + 'static,
) -> Result<(), NativeWebviewError> {
    let guarded_controller = controller.clone();
    let lifecycle = Arc::new(move |event| {
        let _ = unsafe { guarded_controller.SetIsVisible(false) };
        lifecycle(event);
    });
    let install = || -> windows::core::Result<()> {
        let core = unsafe { controller.CoreWebView2() }?;
        let settings = unsafe { core.Settings() }?;
        unsafe {
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            settings.SetAreDevToolsEnabled(false)?;
            settings.SetAreDefaultContextMenusEnabled(false)?;
            settings.SetIsStatusBarEnabled(false)?;
            settings.SetIsZoomControlEnabled(false)?;
            settings.SetIsBuiltInErrorPageEnabled(false)?;
            // The single captured message receiver is the only native bridge.
            settings.SetIsWebMessageEnabled(true)?;
            settings
                .cast::<ICoreWebView2Settings3>()?
                .SetAreBrowserAcceleratorKeysEnabled(false)?;
            let settings4 = settings.cast::<ICoreWebView2Settings4>()?;
            settings4.SetIsGeneralAutofillEnabled(false)?;
            settings4.SetIsPasswordAutosaveEnabled(false)?;
            controller
                .cast::<ICoreWebView2Controller4>()?
                .SetAllowExternalDrop(false)?;
        }

        let mut token = 0_i64;
        let source_lifecycle = Arc::clone(&lifecycle);
        let changed = SourceChangedEventHandler::create(Box::new(move |source_core, _| {
            let mut source = PWSTR::null();
            let permitted = source_core
                .is_some_and(|core| unsafe { core.Source(&mut source) }.is_ok())
                && take_pwstr(source) == exact_document_source;
            if !permitted {
                source_lifecycle(ComponentRealmEvent::DocumentSourceDenied);
            }
            Ok(())
        }));
        unsafe { core.add_SourceChanged(&changed, &mut token) }?;
        let deny_permission = PermissionRequestedEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                unsafe {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    args.cast::<ICoreWebView2PermissionRequestedEventArgs2>()?
                        .SetHandled(true)?;
                }
            }
            Ok(())
        }));
        unsafe { core.add_PermissionRequested(&deny_permission, &mut token) }?;

        let deny_frame = NavigationStartingEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                unsafe { args.SetCancel(true) }?;
            }
            Ok(())
        }));
        unsafe { core.add_FrameNavigationStarting(&deny_frame, &mut token) }?;

        let deny_auth = BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                unsafe { args.SetCancel(true) }?;
            }
            Ok(())
        }));
        unsafe {
            core.cast::<ICoreWebView2_10>()?
                .add_BasicAuthenticationRequested(&deny_auth, &mut token)
        }?;

        let deny_certificate =
            ClientCertificateRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    unsafe {
                        args.SetCancel(true)?;
                        args.SetHandled(true)?;
                    }
                }
                Ok(())
            }));
        unsafe {
            core.cast::<ICoreWebView2_5>()?
                .add_ClientCertificateRequested(&deny_certificate, &mut token)
        }?;

        let deny_external = LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                unsafe { args.SetCancel(true) }?;
            }
            Ok(())
        }));
        unsafe {
            core.cast::<ICoreWebView2_18>()?
                .add_LaunchingExternalUriScheme(&deny_external, &mut token)
        }?;

        let source_aware = core.cast::<ICoreWebView2_22>()?;
        unsafe {
            source_aware.AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )
        }?;
        let environment = environment.clone();
        let permits_request = Arc::new(permits_request);
        let request_guard = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let permitted = (|| {
                let source_args = args
                    .cast::<ICoreWebView2WebResourceRequestedEventArgs2>()
                    .ok()?;
                let mut source = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL;
                unsafe { source_args.RequestedSourceKind(&mut source) }.ok()?;
                if source != COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT {
                    return Some(false);
                }
                let request = unsafe { args.Request() }.ok()?;
                let mut uri = PWSTR::null();
                unsafe { request.Uri(&mut uri) }.ok()?;
                let uri = take_pwstr(uri);
                let mut method = PWSTR::null();
                unsafe { request.Method(&mut method) }.ok()?;
                let method = take_pwstr(method);
                Some(permits_request(&method, &uri))
            })()
            .unwrap_or(false);
            if !permitted {
                let response = unsafe {
                    environment.CreateWebResourceResponse(
                        None,
                        403,
                        &HSTRING::from("Forbidden"),
                        &HSTRING::from("Content-Length: 0\r\nCache-Control: no-store\r\n"),
                    )
                }?;
                unsafe { args.SetResponse(&response) }?;
            }
            Ok(())
        }));
        unsafe { core.add_WebResourceRequested(&request_guard, &mut token) }?;
        let process_lifecycle = Arc::clone(&lifecycle);
        let failed = ProcessFailedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
            unsafe { args.ProcessFailedKind(&mut kind) }?;
            let event = match kind {
                COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => {
                    ComponentRealmEvent::ProcessFailed
                }
                COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => {
                    ComponentRealmEvent::RendererUnresponsive
                }
                _ => return Ok(()),
            };
            process_lifecycle(event);
            Ok(())
        }));
        unsafe { core.add_ProcessFailed(&failed, &mut token) }
    };
    install().map_err(|_| NativeWebviewError::ComponentRealmGuardInstallFailed)
}

pub fn post_component_realm_json(
    controller: &ICoreWebView2Controller,
    json: &str,
) -> Result<(), NativeWebviewError> {
    let core = unsafe { controller.CoreWebView2() }
        .map_err(|_| NativeWebviewError::ComponentRealmReplyFailed)?;
    unsafe { core.PostWebMessageAsJson(&HSTRING::from(json)) }
        .map_err(|_| NativeWebviewError::ComponentRealmReplyFailed)
}
