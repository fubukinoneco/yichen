//! Synthetic, no login, no application state or IPC commands. Called by tools/verify/conversation-html-native.mjs.
#[cfg(windows)]
#[path = "../src/conversation_html.rs"]
mod conversation_html;

#[cfg(not(windows))]
fn main() { panic!("Windows WebView2 required") }

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::{borrow::Cow, collections::BTreeMap, env, fs, path::PathBuf, sync::mpsc, time::Duration};
    use tauri::{Assets, Context, Manager, PackageInfo, Pattern, Runtime, WebviewUrl, WebviewWindowBuilder};
    use tauri::utils::{acl::{capability::Capability, manifest::Manifest, resolved::Resolved}, assets::{AssetKey, AssetsIter, CspHash}, config::Config, platform::Target};
    struct FixtureAssets(BTreeMap<String, Vec<u8>>);

impl<R: Runtime> Assets<R> for FixtureAssets {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        self.0
            .get(key.as_ref())
            .map(|value| Cow::Borrowed(value.as_slice()))
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(
            self.0
                .iter()
                .map(|(key, value)| (Cow::Borrowed(key.as_str()), Cow::Borrowed(value.as_slice()))),
        )
    }

    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}


    let scratch = PathBuf::from(env::var_os("YICHEN_ARTIFACT_OUTPUT").ok_or("managed scratch required")?).canonicalize()?;
    if !scratch.starts_with(PathBuf::from(".tmp/managed-runs").canonicalize()?) || !scratch.ends_with("scratch") {
        return Err("wrong scratch directory".into());
    }
    let profile = scratch.join("webview-test-profile");
    fs::create_dir(&profile)?;
    let assets = FixtureAssets(BTreeMap::from([
        ("/index.html".into(), br#"<!doctype html><script defer src="/fixture.js"></script>"#.to_vec()),
        ("/fixture.js".into(), include_bytes!("conversation_html_fixture.js").to_vec()),
        ("/assets/html-vm-worker.js".into(), fs::read(scratch.join("assets/html-vm-worker.js"))?),
    ]));
    let mut config: Config = serde_json::from_str(include_str!("../tauri.conf.json"))?;
    config.identifier = "io.yichen.qa.expression".into();
    config.app.windows.clear();
    config.build.dev_url = None;
    config.app.security.dev_csp = config.app.security.csp.clone();
    let manifests = BTreeMap::<String, Manifest>::new();
    let acl = Resolved::resolve(&manifests, BTreeMap::<String, Capability>::new(), Target::Windows)?;
    let context = Context::new(config, Box::new(assets), None, None, PackageInfo {
        name: "Expression fixture".into(), version: "0.0.0".parse()?, authors: "", description: "", crate_name: "expression_fixture"
    }, Pattern::Brownfield, tauri::runtime_authority!(manifests, acl), None);
    let (tx, rx) = mpsc::channel();
    let (version_tx, version_rx) = mpsc::channel();
    let app = tauri::Builder::default().setup(move |app| {
        let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
            .visible(false).focused(false).data_directory(profile)
            .additional_browser_args("--disable-background-networking --no-first-run")
            .on_web_resource_request(|request, response| conversation_html::apply_worker_policy(&request, response))
            .on_document_title_changed(move |webview, title| {
                if title.starts_with("qa:") {
                    let _ = tx.send(title);
                    webview.app_handle().exit(0);
                }
            }).build()?;
        win.with_webview(move |webview| {
            let _ = version_tx.send(yichen_webview_native::runtime::controller_version(&webview.controller()));
        })?;
        let watchdog = app.handle().clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(25));
            watchdog.exit(1);
        });
        Ok(())
    }).build(context)?;
    app.run_return(|_, _| {});
    let version = version_rx.try_recv()??;
    let phase = rx.try_recv().unwrap_or_else(|_| "qa:timeout".into());
    println!("{}", serde_json::json!({"runtime":version,"result":phase}));
    if phase != "qa:complete" { return Err("worker did not finish".into()); }
    Ok(())
}
