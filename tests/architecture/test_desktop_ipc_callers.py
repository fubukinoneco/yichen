from __future__ import annotations

from pathlib import Path

import pytest

from tools.architecture.check_desktop_ipc_callers import (
    DESKTOP_DISPATCH, DESKTOP_DISPATCH_MACROS, WINDOW_GUARDS, check_desktop_callers,
)


ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "apps/yichen-desktop/src-tauri/src"


def crate(source: Path, paths: str, declarations: str = "", files: dict[str, str] | None = None, *,
          handler: str = "tauri::generate_handler") -> Path:
    source.mkdir()
    (source / "main.rs").write_text(
        f"{declarations}\nfn main() {{\n    builder.invoke_handler({handler}![{paths}]);\n}}\n",
        encoding="utf-8",
    )
    for name, contents in (files or {}).items():
        path = source / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8")
    return source


def command(name: str, parameter: str = "caller: tauri::Webview") -> str:
    return f"#[tauri::command]\npub fn {name}({parameter}) {{}}\n"


def dispatch_macros() -> str:
    return "\n".join(f"macro_rules! {name} {{ {body} }}" for name, body in DESKTOP_DISPATCH_MACROS.items())


def test_bounded_dispatch_resolves_exact_renamed_and_default_names(tmp_path: Path) -> None:
    source = crate(tmp_path / "src", 'nested::entry => "first", other', dispatch_macros() + '''
        mod nested {
            #[tauri::command(rename = "first")]
            fn entry(caller: tauri::Webview) {}
        }
    ''' + command("other"), handler=DESKTOP_DISPATCH)
    assert check_desktop_callers(source, require_live2d=False, require_bounded_dispatch=True) == (2, 0, [])


@pytest.mark.parametrize(("registration", "declared"), [('entry', 'renamed'), ('entry => "other"', 'renamed')])
def test_bounded_dispatch_rejects_missing_or_wrong_wire_alias(tmp_path: Path, registration: str, declared: str) -> None:
    source = crate(tmp_path / "src", registration, dispatch_macros() + f'''
        #[tauri::command(rename = "{declared}")]
        fn entry(caller: tauri::Webview) {{}}
    ''', handler=DESKTOP_DISPATCH)
    _, _, failures = check_desktop_callers(source, require_live2d=False)
    assert len(failures) == 1 and f"does not match Tauri command {declared}" in failures[0]


def test_bounded_dispatch_does_not_relax_caller_policy_or_unique_registration(tmp_path: Path) -> None:
    source = crate(tmp_path / "src", 'entry => "wire", wire', dispatch_macros() + '''
        #[tauri::command(rename = "wire")]
        fn entry(caller: tauri::Window) {}
    ''' + command("wire"), handler=DESKTOP_DISPATCH)
    assert check_desktop_callers(source, require_live2d=False) == (2, 0, [
        "entry: forbidden injected Window/WebviewWindow parameter (caller: Window); use the actual tauri::Webview",
        "wire: duplicate desktop IPC command registration for wire name wire",
    ])


@pytest.mark.parametrize(("extra", "old", "new", "message"), [
    ("", "#[inline(never)]", "", "retain its bounded Tauri forwarding"),
    ("use other::desktop_ipc_name;", "", "", "binding is not local"),
    ("macro_rules! stringify { ($name:ident) => { \"spoof\" }; }", "", "", "may not be shadowed"),
    ("generate_other_dispatch!();", "", "", "may not be shadowed"),
    ("", "macro_rules! desktop_ipc_name", "#[cfg(test)] macro_rules! desktop_ipc_name", "unconditional root bindings"),
])
def test_bounded_dispatch_rejects_modified_or_shadowed_macro(
    tmp_path: Path, extra: str, old: str, new: str, message: str,
) -> None:
    declarations = dispatch_macros()
    if old:
        assert old in declarations
        declarations = declarations.replace(old, new, 1)
    source = crate(tmp_path / "src", "entry", declarations + "\n" + extra + "\n" + command("entry"),
                   handler=DESKTOP_DISPATCH)
    with pytest.raises(ValueError, match=message):
        check_desktop_callers(source, require_live2d=False)


def test_production_gate_rejects_the_old_unbounded_registry(tmp_path: Path) -> None:
    source = crate(tmp_path / "src", "entry", command("entry"))
    with pytest.raises(ValueError, match="one explicit bounded"):
        check_desktop_callers(source, require_live2d=False, require_bounded_dispatch=True)


def test_renamed_commands_are_distinct_by_wire_name_not_rust_identifier(tmp_path: Path) -> None:
    source = crate(tmp_path / "src", "one::entry, two::entry", '''
        mod one {
            #[tauri::command(rename = "first")]
            fn entry(caller: tauri::Webview) {}
        }
        mod two {
            use tauri::command as ipc;
            #[ipc(rename = "second",)]
            fn entry(caller: tauri::Webview) {}
        }
    ''')
    assert check_desktop_callers(source, require_live2d=False) == (2, 0, [])


def test_wire_name_cannot_shadow_a_different_registered_function(tmp_path: Path) -> None:
    source = crate(tmp_path / "src", "entry, wire", '''
        #[tauri::command(rename = "wire")]
        fn entry(caller: tauri::Webview) {}
    ''' + command("wire"))
    assert check_desktop_callers(source, require_live2d=False) == (
        2, 0, ["wire: duplicate desktop IPC command registration for wire name wire"],
    )


def test_renamed_command_still_checks_the_resolved_caller_type(tmp_path: Path) -> None:
    source = crate(tmp_path / "src", "entry", '''
        use tauri::Window as NativeWindow;
        #[tauri::command(rename = "wire")]
        fn entry(caller: NativeWindow) {}
    ''')
    _, _, failures = check_desktop_callers(source, require_live2d=False)
    assert len(failures) == 1 and "entry: forbidden injected Window/WebviewWindow parameter" in failures[0]


def test_rename_is_only_recognized_on_the_tauri_command_attribute(tmp_path: Path) -> None:
    source = crate(tmp_path / "src", "entry", '''
        use other::command as ipc;
        mod other { pub fn command() {} }
        #[ipc(rename = "wire")]
        fn entry(caller: tauri::Webview) {}
    ''')
    _, _, failures = check_desktop_callers(source, require_live2d=False)
    assert len(failures) == 1 and "entry: unsupported attribute on registered command" in failures[0]


@pytest.mark.parametrize("options", [
    'rename = concat!("wi", "re")',
    r'rename = "w\x69re"',
    'rename = ""',
    'rename = "wire", rename = "other"',
    'rename = "wire", root = "other"',
    'rename_all = "snake_case"',
])
def test_unknown_tauri_command_options_fail_closed(tmp_path: Path, options: str) -> None:
    source = crate(tmp_path / "src", "entry", f"""
        #[tauri::command({options})]
        fn entry(caller: tauri::Webview) {{}}
    """)
    _, _, failures = check_desktop_callers(source, require_live2d=False)
    assert failures == ["entry: unsupported Tauri command options; expected one literal rename"]


def test_registry_resolves_nested_modules_imports_and_actual_planning_template(tmp_path: Path) -> None:
    source = crate(
        tmp_path / "src",
        "local, imported, bridge::reexported, mapped::nested::wrapped, planning::generated,",
        r'''
        // .invoke_handler(tauri::generate_handler![bad])
        const DECOY: &str = r#"generate_handler![bad]"#;
        mod bridge;
        mod planning;
        mod unregistered;
        #[path = "commands/alternate.rs"] mod mapped;
        use bridge::api::imported;
        use tauri::{Webview as Actual, Window as NativeWindow};
        struct Request<T>(T);
        #[tauri::command]
        fn local(caller: Actual, request: Request<Vec<Option<String>>>) -> NativeWindow {
            let native_handle: tauri::WebviewWindow = native();
            native()
        }
        ''',
        {
            "bridge.rs": '''
                pub mod api;
                pub use self::api::second as reexported;
                pub use tauri::Webview as Caller;
            ''',
            "bridge/api.rs": "use super::*;\n" + command("imported", "caller: Caller") + command("second"),
            "commands/alternate.rs": f"pub mod nested {{ {command('wrapped')} }}",
            "planning/mod.rs": '''
                use tauri::Webview as Caller;
                macro_rules! command {
                    ($entry:ident, $operation:literal) => {
                        #[tauri::command]
                        pub async fn $entry(caller: Caller, values: Vec<String>) {
                            dispatch($operation);
                        }
                    };
                }
                command!(generated, "planning.example",);
            ''',
            "unregistered.rs": command("legacy", "caller: tauri::Window"),
        },
    )
    assert check_desktop_callers(source, require_live2d=False) == (5, 0, [])


@pytest.mark.parametrize(
    ("imports", "parameter"),
    [
        ("", "caller: tauri::Window"),
        ("", "caller: ::tauri::webview::WebviewWindow"),
        ("use tauri::window::{Window as Caller};", "caller: Caller"),
        ("use tauri as host; use host::Window as Caller;", "caller: Caller"),
        ("extern crate tauri as host;", "caller: host::Window"),
        ("use tauri::WebviewWindow as Option;", "caller: Option"),
        ("use tauri::Window as r#type;", "caller: r#type"),
        ("type Caller = Option<Box<tauri::WebviewWindow>>;", "caller: Caller"),
        ("type Identity<T> = T;", "caller: Identity<tauri::window::Window>"),
        ("mod reexport { pub use tauri::Window as Caller; }", "caller: reexport::Caller"),
        ("mod hidden { pub type Caller = tauri::Window; } use hidden::*;", "caller: Caller"),
        ("", "caller: tauri::State<'_, Option<tauri::WebviewWindow>>"),
    ],
)
def test_forbidden_registered_window_types_cannot_be_hidden_by_aliases(
    tmp_path: Path, imports: str, parameter: str,
) -> None:
    source = crate(tmp_path / "src", "entry", imports + "\n" + command("entry", parameter))
    commands, exceptions, failures = check_desktop_callers(source, require_live2d=False)
    assert (commands, exceptions) == (1, 0)
    assert len(failures) == 1
    assert "entry: forbidden injected Window/WebviewWindow parameter" in failures[0]


@pytest.mark.parametrize(
    ("declarations", "parameter", "message"),
    [
        ("", "caller: Missing", "unresolved parameter type Missing"),
        ("", "caller: resolve_type!()", "unsupported parameter type"),
        ("type Caller = Alias; type Alias = Caller;", "caller: Caller", "cyclic parameter type alias"),
        ("type Caller<T = tauri::Window> = T;", "caller: Caller", "implicit generic default"),
        ("", "caller: <Runtime as Projection>::Caller", "unsupported opaque or projected parameter type"),
    ],
)
def test_unsupported_parameter_shapes_fail_closed(
    tmp_path: Path, declarations: str, parameter: str, message: str,
) -> None:
    source = crate(tmp_path / "src", "entry", declarations + "\n" + command("entry", parameter))
    _, _, failures = check_desktop_callers(source, require_live2d=False)
    assert len(failures) == 1
    assert message in failures[0]


def test_external_glob_in_command_scope_fails_closed(tmp_path: Path) -> None:
    source = crate(
        tmp_path / "src", "host::entry",
        f"mod host {{ use tauri::*; {command('entry', 'caller: SomeAlias')} }}",
    )
    assert "unsupported glob" in check_desktop_callers(source, require_live2d=False)[2][0]


@pytest.mark.parametrize(
    ("paths", "declarations", "message"),
    [
        ("missing::entry", "", "unresolved desktop command registration"),
        ("entry", "unknown_macro!(entry);", "unresolved desktop command registration"),
        ("entry", "fn entry() {}", "exactly one Tauri command attribute"),
        ("entry, entry", command("entry"), "duplicate desktop IPC command registration"),
        (
            "one::entry, two::entry",
            f"mod one {{ {command('entry')} }} mod two {{ {command('entry')} }}",
            "duplicate desktop IPC command registration",
        ),
        (
            "one::entry, other_name",
            f"mod one {{ {command('entry')} }} use one::entry as other_name;",
            "duplicate desktop IPC command registration",
        ),
        ("entry", command("entry") * 2, "expected one command definition"),
    ],
)
def test_unresolved_or_duplicate_command_registration_is_not_silently_skipped(
    tmp_path: Path, paths: str, declarations: str, message: str,
) -> None:
    source = crate(tmp_path / "src", paths, declarations)
    assert any(message in failure for failure in check_desktop_callers(source, require_live2d=False)[2])


def test_command_macro_parameters_are_taken_from_expansion(tmp_path: Path) -> None:
    source = crate(
        tmp_path / "src", "planning::entry", "mod planning;",
        {"planning.rs": '''
            use tauri::Window as Hidden;
            macro_rules! command {
                ($name:ident, $operation:literal) => {
                    #[tauri::command]
                    fn $name(caller: Hidden) { dispatch($operation); }
                }
            }
            command!(entry, "operation");
        '''},
    )
    assert "forbidden injected Window/WebviewWindow" in check_desktop_callers(source, require_live2d=False)[2][0]
    path = source / "planning.rs"
    path.write_text(
        path.read_text(encoding="utf-8").replace("$operation:literal", "$operation:expr"),
        encoding="utf-8",
    )
    assert "unsupported planning command macro matcher" in check_desktop_callers(source, require_live2d=False)[2][0]


def test_actual_desktop_registrations_include_both_guarded_command_macros() -> None:
    commands, exceptions, failures = check_desktop_callers(DESKTOP, require_bounded_dispatch=True)
    assert not failures, "\n".join(dict.fromkeys(failure.partition(": ")[2] for failure in failures))
    assert commands > exceptions == len(WINDOW_GUARDS)


def guarded_adapter(namespace: str, macro: str, fragment: str, route: str) -> str:
    owner = "" if fragment == "literal" else """
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        workbench.ensure_person_active(&scope.native.owner_person_id)?;
    """
    return f'''
        use serde_json::{{Value, json}};
        use tauri::{{AppHandle, Manager}};
        use yichen_contracts::{{CommandEnvelope, CommandResponseEnvelope}};
        use crate::auth::DesktopIdentityState;
        use crate::llm_workbench::DesktopLlmWorkbenchState;
        async fn invoke(app: AppHandle, webview: tauri::Webview, request: CommandEnvelope<Value>, operation: &'static str)
            -> Result<CommandResponseEnvelope<Value>, &'static str> {{
            if webview.label() != "main" {{ return Err("{namespace}.local_owner_required"); }}
            request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
            if request.command != operation || !request.payload.is_object() {{
                return Err("desktop.invalid_command_name");
            }}
            tauri::async_runtime::spawn_blocking(move || {{
                let identity = app.state::<DesktopIdentityState>();
                let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
                {owner}
                let trace = request.trace.child(crate::ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
                identity.check_interconnect_scope(&scope)?;
                {route}
                identity.check_interconnect_scope(&scope)?;
                CommandResponseEnvelope::succeeded(trace, request.command_id, value)
                    .map_err(|_| "desktop.response_envelope_unavailable")
            }}).await.map_err(|_| "{namespace}.worker_unavailable")?
        }}
        macro_rules! {macro} {{
            ($name:ident, $operation:{fragment}) => {{
                #[tauri::command]
                pub(crate) async fn $name(app: AppHandle, webview: tauri::Webview, request: CommandEnvelope<Value>)
                    -> Result<CommandResponseEnvelope<Value>, &'static str> {{
                    invoke(app, webview, request, $operation).await
                }}
            }};
        }}
    '''


# Mutate independent specimens of the audited adapters. The integration test
# separately checks the live registrations for drift.
CONVERSATION_ADAPTER = guarded_adapter("conversation.framework", "conversation_command", "expr", '''
    let mut native = identity_payload(&scope, operation, request.payload);
    native["local_document_available"] = json!(crate::browser::local_document::can_accept_document(&app) == Ok(true));
    let value = workbench.native_conversation_request(
        &scope.native.owner_person_id, trace.clone(), native,
    )?;
''') + '''
    use crate::auth::AuthenticatedInterconnectScope;
    pub(crate) const DIRECTORY_MUTATION_RECEIPT: &str = "conversation.framework.mutation.receipt";
    fn identity_payload(scope: &AuthenticatedInterconnectScope, operation: &str, payload: Value) -> Value {
        json!({
            "owner_person_id": scope.native.owner_person_id,
            "subject_id": scope.native.native_principal_id,
            "workspace_id": scope.native.personal_workspace_id,
            "identity_epoch": scope.epoch,
            "operation": operation,
            "payload": payload,
        })
    }
    conversation_command!(conversation_framework_mutation_receipt, DIRECTORY_MUTATION_RECEIPT);
    conversation_command!(conversation_framework_project_usage, "conversation.framework.project.usage");
'''


SETTINGS_ADAPTER = guarded_adapter("llm.workbench.settings", "settings_command", "literal", '''
    let value = match operation {
        "llm.management.channel_cache.status" | "llm.management.channel_cache.refresh" => {
            if request.payload != json!({}) { return Err("desktop.invalid_command_payload"); }
            let workbench = app.state::<DesktopLlmWorkbenchState>();
            workbench.ensure_person_active(&scope.native.owner_person_id)?;
            if operation.ends_with(".status") {
                workbench.channel_cache_status(&scope.native.owner_person_id, trace.clone())?
            } else {
                workbench.channel_cache_refresh(&scope.native.owner_person_id, trace.clone())?
            }
        }
        "beichen.channels.snapshot" | "beichen.channels.apply" | "beichen.channels.test"
        | "beichen.search.channels.snapshot" | "beichen.search.channels.apply" => {
            let mut payload = request.payload;
            if operation == "beichen.channels.apply" {
                payload.as_object_mut().ok_or("desktop.invalid_command_payload")?
                    .entry("caller_idempotency_key").or_insert_with(|| json!(format!("desktop-provider-{}", request.command_id)));
            }
            app.state::<DesktopBeichenState>().channel_management_operation(
                &scope.native.owner_person_id, operation, payload, trace.clone(),
            )?
        }
        _ => return Err("desktop.invalid_command_name"),
    };
''') + '''
    use crate::beichen::DesktopBeichenState;
    settings_command!(beichen_channels_apply, "beichen.channels.apply");
    settings_command!(llm_workbench_channel_cache_refresh, "llm.management.channel_cache.refresh");
'''


@pytest.fixture
def guarded_commands(tmp_path: Path) -> Path:
    source = crate(
        tmp_path / "src",
        "conversation_workbench::conversation_framework_mutation_receipt, "
        "conversation_workbench::conversation_framework_project_usage, "
        "workbench_settings_commands::beichen_channels_apply, "
        "workbench_settings_commands::llm_workbench_channel_cache_refresh",
        """
        mod auth { pub struct AuthenticatedInterconnectScope; pub struct DesktopIdentityState; }
        mod llm_workbench { pub struct DesktopLlmWorkbenchState; }
        mod beichen { pub struct DesktopBeichenState; }
        mod conversation_attachment_ingress {
            pub const WORKBENCH_SELECT: &str = "conversation.framework.attachment.select";
        }
        mod conversation_workbench;
        mod workbench_settings_commands;
        """,
        {
            "conversation_workbench.rs": CONVERSATION_ADAPTER,
            "workbench_settings_commands.rs": SETTINGS_ADAPTER,
        },
    )
    (source.parent / "Cargo.toml").write_text(
        '[dependencies]\nserde_json = "1"\nyichen-contracts = "1"\n', encoding="utf-8",
    )
    return source


def test_guarded_macro_fixture_accepts_local_const_and_exact_settings_operations(guarded_commands: Path) -> None:
    assert check_desktop_callers(guarded_commands, require_live2d=False) == (4, 0, [])


@pytest.mark.parametrize(
    ("module", "original", "replacement", "message"),
    [
        ("conversation_workbench", "invoke(app, webview, request, $operation).await",
         "bypass(app, webview, request, $operation).await", "only delegate to the authenticated invoke"),
        ("conversation_workbench", "identity.check_interconnect_scope(&scope)?;",
         "// removed the pre-effect check", "retain the main Webview and authenticated owner dispatch guards"),
        ("conversation_workbench", '"subject_id": scope.native.native_principal_id',
         '"subject_id": payload["subject_id"]', "build identity from the authenticated native scope"),
        ("conversation_workbench", "crate::browser::local_document::can_accept_document(&app) == Ok(true)",
         'native["payload"]["local_document_available"] == true',
         "retain the main Webview and authenticated owner dispatch guards"),
        ("conversation_workbench", "crate::browser::local_document::can_accept_document(&app) == Ok(true)",
         "true", "retain the main Webview and authenticated owner dispatch guards"),
        ("conversation_workbench", ", DIRECTORY_MUTATION_RECEIPT);",
         ", resolve_operation());", "unsupported conversation command invocation"),
        ("conversation_workbench", "pub(crate) const DIRECTORY_MUTATION_RECEIPT",
         '#[cfg(test)] pub(crate) const DIRECTORY_MUTATION_RECEIPT', "unconditional local &str constant"),
        ("conversation_workbench", "conversation_framework_mutation_receipt, DIRECTORY_MUTATION_RECEIPT);",
         "conversation_framework_mutation_receipt, WORKBENCH_SELECT);\n"
         "use crate::conversation_attachment_ingress::WORKBENCH_SELECT;",
         "imported conversation operation WORKBENCH_SELECT requires owner dispatch review"),
        ("workbench_settings_commands", 'if webview.label() != "main"',
         'if webview.label() != "guest"', "retain the main Webview and authenticated owner dispatch guards"),
        ("workbench_settings_commands", "identity.authenticated_interconnect_scope()",
         "request.authenticated_interconnect_scope()", "retain the main Webview and authenticated owner dispatch guards"),
        ("workbench_settings_commands", "channel_management_operation(",
         "unchecked_channel_management_operation(", "retain the main Webview and authenticated owner dispatch guards"),
        ("workbench_settings_commands", 'beichen_channels_apply, "beichen.channels.apply"',
         'beichen_channels_apply, "beichen.channels.private"', "unsupported settings owner operation"),
        ("workbench_settings_commands", 'beichen_channels_apply, "beichen.channels.apply"',
         'beichen_channels_apply, "llm.management.child_model_notes.set"',
         "unsupported settings owner operation llm.management.child_model_notes.set; owner dispatch review required"),
        ("workbench_settings_commands", "settings_command!(beichen_channels_apply,",
         "other::settings_command!(beichen_channels_apply,", "unsupported module-level macro"),
    ],
)
def test_guarded_macros_fail_closed_on_fake_dispatch(
    guarded_commands: Path, module: str, original: str, replacement: str, message: str,
) -> None:
    path = guarded_commands / f"{module}.rs"
    source = path.read_text(encoding="utf-8")
    assert original in source
    path.write_text(source.replace(original, replacement, 1), encoding="utf-8")
    commands, exceptions, failures = check_desktop_callers(guarded_commands, require_live2d=False)
    assert (commands, exceptions) == (4, 0)
    assert failures and all(failure.startswith(f"{module}::") and message in failure for failure in failures)


def test_local_main_scope_shadowing_is_not_guessed(tmp_path: Path) -> None:
    source = crate(
        tmp_path / "src", "entry",
        command("entry") + f"mod hidden {{ {command('entry', 'caller: tauri::Window')} }}",
    )
    main = source / "main.rs"
    main.write_text(
        main.read_text(encoding="utf-8").replace("fn main() {", "fn main() { use hidden::entry;"),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="unsupported local Rust binding"):
        check_desktop_callers(source, require_live2d=False)


LIVE2D = '''
    use tauri::WebviewWindow;
    const WINDOW_LABEL: &str = "live2d";
    const REPLY_WINDOW_LABEL: &str = "live2d-reply";
    const STATUS_WINDOW_LABEL: &str = "live2d-status";
    fn is_live2d_window(label: &str) -> bool {
        matches!(label, WINDOW_LABEL | REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL)
    }
    fn is_live2d_model_window(label: &str) -> bool { label == WINDOW_LABEL }
    #[tauri::command]
    fn live2d_window_set_position(window: WebviewWindow) -> Result<(), &'static str> {
        if !is_live2d_model_window(window.label()) { return Err("live2d.model_window_required"); }
        place(window);
        Ok(())
    }
'''


def test_live2d_exception_is_per_command_not_per_file(tmp_path: Path) -> None:
    source = crate(
        tmp_path / "src", "live2d::live2d_window_set_position, live2d::extra", "mod live2d;",
        {"live2d.rs": LIVE2D + command("extra", "window: WebviewWindow")},
    )
    commands, exceptions, failures = check_desktop_callers(source, require_live2d=False)
    assert (commands, exceptions) == (2, 1)
    assert len(failures) == 1 and failures[0].startswith("live2d::extra: forbidden")
    assert len(WINDOW_GUARDS) == 8
    _, _, full_failures = check_desktop_callers(source)
    assert len([failure for failure in full_failures if "exception is not registered" in failure]) == 7


@pytest.mark.parametrize(
    ("old", "new", "message"),
    [
        ('&str = "live2d";', '&str = "main";', "independent label changed"),
        ("label == WINDOW_LABEL", "true", "independent guard changed"),
        ("if !is_live2d_model_window", "place(window.clone()); if !is_live2d_model_window", "leading independent"),
        ('return Err("live2d.model_window_required");', "return Ok(());", "leading independent"),
        ("window: WebviewWindow", "window: tauri::Webview", "stale or changed exact"),
        ("window: WebviewWindow", "window: tauri::Window", "stale or changed exact"),
        ('#[tauri::command]', '#[tauri::command(rename = "other_position")]', "stale or changed exact"),
    ],
)
def test_live2d_exception_cannot_go_stale_or_lose_its_guard(
    tmp_path: Path, old: str, new: str, message: str,
) -> None:
    source = crate(
        tmp_path / "src", "live2d::live2d_window_set_position", "mod live2d;",
        {"live2d.rs": LIVE2D.replace(old, new)},
    )
    _, _, failures = check_desktop_callers(source, require_live2d=False)
    assert len(failures) == 1 and message in failures[0]


def test_verify_architecture_invokes_desktop_caller_gate() -> None:
    runner = (ROOT / "tools/verify/run.mjs").read_text(encoding="utf-8")
    architecture = runner.split("async function verifyArchitecture() {", 1)[1].split("\n}", 1)[0]
    assert 'await run("python", ["tools/architecture/check_desktop_ipc_callers.py"]);' in architecture
