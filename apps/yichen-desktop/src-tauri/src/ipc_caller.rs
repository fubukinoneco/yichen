use tauri::{Runtime, Webview};

/// Identifies the renderer injected by Tauri for this IPC, even when its
/// native window also hosts browser children. Commands still enforce their
/// own origin, authentication, and owner scope requirements.
pub(crate) fn is_main_renderer<R: Runtime>(caller: &Webview<R>) -> bool {
    caller.label() == "main" && caller.window_ref().label() == "main"
}

#[cfg(test)]
pub(crate) fn mock_main_with_child(
    app: &tauri::App<tauri::test::MockRuntime>,
) -> (
    tauri::WebviewWindow<tauri::test::MockRuntime>,
    Webview<tauri::test::MockRuntime>,
) {
    use tauri::webview::WebviewBuilder;
    use tauri::{LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindowBuilder};

    let url = WebviewUrl::App("index.html".into());
    let main = WebviewWindowBuilder::new(app, "main", url.clone())
        .build()
        .expect("main renderer");
    let window = app.get_window("main").expect("main native window");
    let child = window
        .add_child(
            WebviewBuilder::new("browser-surface-test", url),
            LogicalPosition::new(0, 0),
            LogicalSize::new(100, 100),
        )
        .expect("browser child");
    assert_eq!(window.webviews().len(), 2);
    (main, child)
}
