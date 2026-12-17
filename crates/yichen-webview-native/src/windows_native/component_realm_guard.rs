use std::{path::Path, sync::Arc};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT, ICoreWebView2_5, ICoreWebView2_10,
    ICoreWebView2_18, ICoreWebView2_22, ICoreWebView2_27, ICoreWebView2Controller, ICoreWebView2Controller4,
    ICoreWebView2Environment, ICoreWebView2PermissionRequestedEventArgs2, ICoreWebView2Settings3,
    ICoreWebView2Settings4, ICoreWebView2WebResourceRequestedEventArgs2,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BasicAuthenticationRequestedEventHandler, CallDevToolsProtocolMethodCompletedHandler,
    ClientCertificateRequestedEventHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationCompletedEventHandler, NavigationStartingEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, ScreenCaptureStartingEventHandler, SourceChangedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::core::{HSTRING, Interface, PWSTR};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_INSERT, VK_SHIFT};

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
    install_realm_guard(controller, environment, exact_document_source, None, false, permits_request, lifecycle)
}

pub fn install_project_page_realm_guard(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
    inert_source: &'static str,
    author_source: String,
    project_media: bool,
    permits_request: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    lifecycle: impl Fn(ComponentRealmEvent) + Send + Sync + 'static,
) -> Result<(), NativeWebviewError> {
    install_realm_guard(controller, environment, inert_source, Some(author_source), project_media, permits_request, lifecycle)
}

fn install_realm_guard(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
    exact_document_source: &'static str,
    author_source: Option<String>,
    project_media: bool,
    permits_request: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    lifecycle: impl Fn(ComponentRealmEvent) + Send + Sync + 'static,
) -> Result<(), NativeWebviewError> {
    let project_page = author_source.is_some();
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
            // Only the already matched local gallery uses its own prompt and
            // confirm for folder names, tags and cleanup.
            settings.SetAreDefaultScriptDialogsEnabled(project_media)?;
            settings.SetAreDevToolsEnabled(false)?;
            settings.SetAreDefaultContextMenusEnabled(false)?;
            settings.SetIsStatusBarEnabled(false)?;
            settings.SetIsZoomControlEnabled(false)?;
            settings.SetIsBuiltInErrorPageEnabled(false)?;
            // The single captured message receiver is the only native bridge.
            settings.SetIsWebMessageEnabled(!project_page)?;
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
        if project_page {
            let screen = ScreenCaptureStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args { unsafe { args.SetCancel(true)?; args.SetHandled(true)?; } }
                Ok(())
            }));
            let clipboard = AcceleratorKeyPressedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    let mut key = 0;
                    unsafe {
                        args.VirtualKey(&mut key)?;
                        let control = GetKeyState(i32::from(VK_CONTROL.0)) < 0;
                        let shift = GetKeyState(i32::from(VK_SHIFT.0)) < 0;
                        if control && key == u32::from(b'V') || shift && key == u32::from(VK_INSERT.0) {
                            args.SetHandled(true)?;
                        }
                    }
                }
                Ok(())
            }));
            unsafe {
                core.cast::<ICoreWebView2_27>()?.add_ScreenCaptureStarting(&screen, &mut token)?;
                controller.add_AcceleratorKeyPressed(&clipboard, &mut token)?;
            }
        }
        let source_lifecycle = Arc::clone(&lifecycle);
        let changed = SourceChangedEventHandler::create(Box::new(move |source_core, _| {
            let mut source = PWSTR::null();
            let read = source_core.is_some_and(|core| unsafe { core.Source(&mut source) }.is_ok());
            let source = take_pwstr(source);
            let permitted = read && (source == exact_document_source || author_source.as_deref() == Some(&source));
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

/// Author HTML may not load on a controller without the document-input guards.
pub fn verify_project_page_inputs(
    controller: &ICoreWebView2Controller,
    complete: impl FnOnce(bool) + 'static,
) -> Result<(), NativeWebviewError> {
    let install = || -> windows::core::Result<()> {
        let core = unsafe { controller.CoreWebView2() }?;
        let settings = unsafe { core.Settings() }?;
        let mut messages = windows::core::BOOL::from(true);
        let mut objects = windows::core::BOOL::from(true);
        unsafe {
            settings.IsWebMessageEnabled(&mut messages)?;
            settings.AreHostObjectsAllowed(&mut objects)?;
        }
        if messages.as_bool() || objects.as_bool() {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_ACCESSDENIED));
        }
        let mut complete = Some(complete);
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, value| {
            if let Some(complete) = complete.take() {
                complete(status.is_ok() && serde_json::from_str::<serde_json::Value>(&value).ok() == Some(serde_json::json!({})));
            }
            Ok(())
        }));
        unsafe { core.CallDevToolsProtocolMethod(&HSTRING::from("Page.setInterceptFileChooserDialog"),
            &HSTRING::from(r#"{"enabled":true,"cancel":true}"#), &handler) }
    };
    install().map_err(|_| NativeWebviewError::ComponentRealmGuardInstallFailed)
}

pub fn verify_project_page_profile(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
    path: &Path,
) -> Result<(), NativeWebviewError> {
    let profile = crate::browser_profile::read_browser_profile(controller, environment)
        .map_err(|_| NativeWebviewError::ComponentRealmGuardInstallFailed)?;
    let expected = path.canonicalize().map_err(|_| NativeWebviewError::ComponentRealmGuardInstallFailed)?;
    if !profile.in_private || profile.user_data_folder.canonicalize().ok().as_ref() != Some(&expected)
        || !profile.profile_directory.canonicalize().is_ok_and(|actual| actual.starts_with(&expected))
    {
        return Err(NativeWebviewError::ComponentRealmGuardInstallFailed);
    }
    Ok(())
}

pub fn check_project_page_loaded(
    controller: &ICoreWebView2Controller,
    source: String,
    loaded: impl Fn(bool) + 'static,
) -> Result<(), NativeWebviewError> {
    let callback = NavigationCompletedEventHandler::create(Box::new(move |webview, args| {
        if let (Some(webview), Some(args)) = (webview, args) {
            let mut observed = PWSTR::null();
            let read = unsafe { webview.Source(&mut observed) }.is_ok();
            let observed = take_pwstr(observed);
            if read && observed == source {
                let mut ok = windows::core::BOOL::from(false);
                loaded(unsafe { args.IsSuccess(&mut ok) }.is_ok() && ok.as_bool());
            }
        }
        Ok(())
    }));
    unsafe { controller.CoreWebView2().and_then(|core| core.add_NavigationCompleted(&callback, &mut 0_i64)) }
        .map_err(|_| NativeWebviewError::ComponentRealmGuardInstallFailed)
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
