"""Check the caller types of the actual desktop Tauri command registrations."""

from __future__ import annotations

from collections import defaultdict
from dataclasses import dataclass, field
import json
from pathlib import Path
import re
import sys
import tomllib

if __package__:
    from .check_release_schema_matrix import _group_end, _items, _rust_tokens
else:
    from check_release_schema_matrix import _group_end, _items, _rust_tokens


SOURCE = Path(__file__).resolve().parents[2] / "apps/yichen-desktop/src-tauri/src"
IDENT = re.compile(r"[A-Za-z_][A-Za-z_0-9]*\Z")
GROUPS = ("(", "[", "{")
WINDOW_TYPES = {"Window", "WebviewWindow"}
PRELUDE = {
    "bool", "char", "str", "usize", "isize", "f32", "f64", "String", "Option", "Result", "Vec",
    "Box", *[f"{kind}{size}" for kind in ("i", "u") for size in (8, 16, 32, 64, 128)],
}
LABELS = {
    "WINDOW_LABEL": "live2d",
    "REPLY_WINDOW_LABEL": "live2d-reply",
    "STATUS_WINDOW_LABEL": "live2d-status",
}
WINDOW_GUARDS = {
    "live2d_visible_window_rects": ("window.label() != WINDOW_LABEL", "live2d.model_window_required"),
    "live2d_window_start_drag": ("!is_live2d_window(window.label())", "live2d.window_required"),
    "live2d_window_set_position": ("!is_live2d_model_window(window.label())", "live2d.model_window_required"),
    "live2d_window_set_input_region": ("!is_live2d_model_window(window.label())", "live2d.model_window_required"),
    "live2d_surface_set_geometry": ("window.label() != REPLY_WINDOW_LABEL", "live2d.reply_window_required"),
    "live2d_surface_geometry": (
        "!matches!(window.label(), REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL)", "live2d.bubble_window_required",
    ),
    "live2d_surface_hide": (
        "!matches!(window.label(), REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL)", "live2d.bubble_window_required",
    ),
    "live2d_window_ready": (
        "!is_live2d_window(window.label()) || !state.desired_enabled.load(Ordering::SeqCst)", "live2d.window_required",
    ),
}
GUARD_HELPERS = {
    "is_live2d_window": "matches!(label, WINDOW_LABEL | REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL)",
    "is_live2d_model_window": "label == WINDOW_LABEL",
}
GUARDED_COMMAND_MACROS = {
    ("conversation_workbench",): ("conversation_command", "expr", "conversation"),
    ("workbench_settings_commands",): ("settings_command", "literal", "settings"),
}
GUARDED_COMMAND_PARAMETERS = "app: AppHandle, webview: tauri::Webview, request: CommandEnvelope<Value>"
SETTINGS_OPERATIONS = {
    "llm.management.channel_cache.status", "llm.management.channel_cache.refresh",
    "llm.management.child_model_notes.get", "llm.management.child_model_notes.set",
    "beichen.channels.snapshot", "beichen.channels.apply", "beichen.channels.test",
    "beichen.search.channels.snapshot", "beichen.search.channels.apply",
}
CONVERSATION_IDENTITY_PAYLOAD = '''
    json!({
        "owner_person_id": scope.native.owner_person_id,
        "subject_id": scope.native.native_principal_id,
        "workspace_id": scope.native.personal_workspace_id,
        "identity_epoch": scope.epoch,
        "host_version": env!("CARGO_PKG_VERSION"),
        "operation": operation,
        "payload": payload,
    })
'''
CONVERSATION_OWNER_ROUTE = '''
    let mut payload = request.payload;
    let ingress = app.try_state::<ConversationAttachmentIngress>();
    let _selection = if operation == WORKBENCH_SELECT {
        if payload.get("shortcut_ref").is_some() {
            return Err("conversation.framework.attachment_selection_invalid");
        }
        if payload.get("shortcut").is_some() {
            Some(ingress.as_ref().ok_or("conversation.framework.attachment_selection_invalid")?.bind(&scope, &mut payload)?)
        } else { None }
    } else { None };
    let mut native = identity_payload(&scope, operation, payload);
    if !matches!(operation, "conversation.framework.session.sidebar" | "conversation.framework.session.history.read"
        | COPY_SESSION_LINK | RESOLVE_SESSION_LINK | LIST_CITATIONS)
        && !operation.starts_with("conversation.framework.design.") {
        native["local_document_available"] = json!(crate::browser::local_document::can_accept_document(&app) == Ok(true));
        native["computer_use_capture_available"] = json!(computer_use::is_local_available(&app));
    }
    if matches!(operation, "conversation.framework.project.list" | "conversation.framework.session.sidebar") {
        native["project_plugin_coordinator"] = json!(true);
    }
    let page_effect = if matches!(operation, "conversation.framework.project.plugin.pages.commit" | "conversation.framework.project.plugin.pages.remove"
        | "conversation.framework.project.plugin.release" | "conversation.framework.project.plugin.delete" | "conversation.framework.project.delete")
    {
        native.pointer("/payload/project_id").and_then(Value::as_str).filter(|id| object_id(id)).map(str::to_owned)
    } else { None };
    let value = if project_plugin::handles(operation) {
        project_plugin::coordinate(&app, &scope, operation, &native)
    } else { workbench.native_conversation_request(
        &scope.native.owner_person_id, trace.clone(),
        native,
    ) };
    if let Some(project) = page_effect {
        crate::conversation_project_pages::invalidate_project(&app, project);
    }
    let value = value?;
'''
ENSURE_WORKBENCH_OWNER = '''
    let workbench = app.state::<DesktopLlmWorkbenchState>();
    workbench.ensure_person_active(&scope.native.owner_person_id)?;
'''
SETTINGS_CHAT_CATALOG = '''
    let catalog_revision = snapshot.get("catalog_revision")?.as_u64()?;
    let mut models = Vec::new();
    for row in snapshot.get("channels")?.as_array()? {
        let channel = row.get("channel")?;
        let channel_id = channel.get("channel_id")?.as_str()?;
        for model in channel.get("models")?.as_array()? {
            let model_id = model.get("model_id")?.as_str()?;
            if model.get("operations")?.as_array()?.iter().any(|op| op.as_str() == Some("chat")) {
                models.push([channel_id, model_id]);
            }
        }
    }
    Some(json!({"catalog_revision": catalog_revision, "registered_chat_models": models}))
'''
SETTINGS_OWNER_ROUTE = '''
    let value = match operation {
        "llm.management.channel_cache.status" | "llm.management.channel_cache.refresh" => {
            if request.payload != json!({}) {
                return Err("desktop.invalid_command_payload");
            }
            let workbench = app.state::<DesktopLlmWorkbenchState>();
            workbench.ensure_person_active(&scope.native.owner_person_id)?;
            if operation.ends_with(".status") {
                workbench.channel_cache_status(&scope.native.owner_person_id, trace.clone())?
            } else {
                workbench.channel_cache_refresh(&scope.native.owner_person_id, trace.clone())?
            }
        }
        "llm.management.child_model_notes.get" | "llm.management.child_model_notes.set" => {
            let mut payload = request.payload;
            let fields = payload.as_object_mut().ok_or("desktop.invalid_command_payload")?;
            if (operation.ends_with(".get") && !fields.is_empty()) ||
                (operation.ends_with(".set") && (!fields.contains_key("expected_revision") || !fields.contains_key("notes")
                    || fields.keys().any(|key| !matches!(key.as_str(), "expected_revision" | "notes" | "enabled"))))
            {
                return Err("desktop.invalid_command_payload");
            }
            let owner = &scope.native.owner_person_id;
            let catalog = app.state::<DesktopBeichenState>()
                .channel_management_operation(owner, "beichen.channels.snapshot", json!({}), trace.clone())
                .ok().as_ref().and_then(registered_chat_models).unwrap_or(Value::Null);
            fields.insert("catalog".to_owned(), catalog);
            identity.check_interconnect_scope(&scope)?;
            let workbench = app.state::<DesktopLlmWorkbenchState>();
            workbench.ensure_person_active(owner)?;
            workbench.child_model_notes(owner, operation, trace.clone(), payload)?
        }
        "beichen.channels.snapshot" | "beichen.channels.apply" | "beichen.channels.test"
        | "beichen.search.channels.snapshot" | "beichen.search.channels.apply" => {
            let mut payload = request.payload;
            if operation == "beichen.channels.apply" {
                payload.as_object_mut().ok_or("desktop.invalid_command_payload")?
                    .entry("caller_idempotency_key").or_insert_with(|| json!(format!("desktop-provider-{}", request.command_id)));
            }
            let result = app.state::<DesktopBeichenState>().channel_management_operation(
                &scope.native.owner_person_id, operation, payload, trace.clone(),
            )?;
            if operation == "beichen.channels.apply" && result.pointer("/catalog/disposition").and_then(Value::as_str) == Some("applied") {
                if let Some(catalog) = result.pointer("/catalog/snapshot").and_then(registered_chat_models) {
                    identity.check_interconnect_scope(&scope)?;
                    let app = app.clone();
                    let scope = scope.clone();
                    let trace = trace.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        if app.state::<DesktopIdentityState>().check_interconnect_scope(&scope).is_ok() {
                            let _ = app.state::<DesktopLlmWorkbenchState>().child_model_notes(&scope.native.owner_person_id,
                                "llm.management.child_model_notes.get", trace, json!({"catalog": catalog}));
                        }
                    });
                }
            }
            result
        }
        _ => return Err("desktop.invalid_command_name"),
    };
'''

RustPath = tuple[str, ...]
Tokens = list[str]
DESKTOP_DISPATCH = "desktop_invoke_handler"
DESKTOP_DISPATCH_MACROS = {
    "desktop_ipc_name": '''
        ($wire:literal => $($path:ident)::+) => { $wire };
        (=> $module:ident :: $($rest:ident)::+) => { desktop_ipc_name!(=> $($rest)::+) };
        (=> $name:ident) => { stringify!($name) };
    ''',
    DESKTOP_DISPATCH: '''
        ($($($command:ident)::+ $(=> $wire:literal)?),+ $(,)?) => {
            |invoke: tauri::ipc::Invoke<tauri::Wry>| {
                #[deny(unreachable_patterns)]
                let dispatch: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = match invoke.message.command() {
                    $(desktop_ipc_name!($($wire)? => $($command)::+) => {
                        #[inline(never)]
                        fn dispatch_one(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
                            let handle: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![$($command)::+];
                            handle(invoke)
                        }
                        dispatch_one
                    },)+
                    _ => return false,
                };
                dispatch(invoke)
            }
        };
    ''',
}


def _tokens(source: str) -> Tokens:
    tokens = _rust_tokens(source)
    result = []
    index = 0
    while index < len(tokens):
        if tokens[index:index + 2] == ["r", "#"] and index + 2 < len(tokens) and IDENT.fullmatch(tokens[index + 2]):
            result.append(tokens[index + 2])
            index += 3
        else:
            result.append(tokens[index])
            index += 1
    return result


def _path(tokens: Tokens) -> RustPath:
    leading = ("",) if tokens[:1] == ["::"] else ()
    parts = tokens[len(leading):]
    if not parts or len(parts) % 2 != 1 or any(not IDENT.fullmatch(p) for p in parts[::2]):
        raise ValueError(f"unsupported Rust path: {' '.join(tokens)}")
    if any(p != "::" for p in parts[1::2]):
        raise ValueError(f"unsupported Rust path: {' '.join(tokens)}")
    return leading + tuple(parts[::2])


def _wire_name(literal: str, error: str) -> str:
    name = re.fullmatch(r'"([A-Za-z_][A-Za-z_0-9]*)"', literal)
    if name is None:
        raise ValueError(error)
    return name[1]


def _tauri_rename(options: Tokens) -> str:
    error = "unsupported Tauri command options; expected one literal rename"
    if _group_end(options, 0) != len(options) - 1:
        raise ValueError(error)
    items = _items(options[1:-1])
    if len(items) != 1 or len(items[0]) != 3 or items[0][:2] != ["rename", "="]:
        raise ValueError(error)
    return _wire_name(items[0][2], error)


def _attrs(tokens: Tokens, index: int) -> tuple[list[Tokens], int]:
    attrs = []
    while tokens[index:index + 1] == ["#"]:
        inner = tokens[index:index + 2] == ["#", "!"]
        start = index + (2 if inner else 1)
        if tokens[start:start + 1] != ["["]:
            raise ValueError("unsupported Rust attribute")
        end = _group_end(tokens, start)
        if not inner:
            attrs.append(tokens[start + 1:end])
        index = end + 1
    return attrs, index


def _visibility(tokens: Tokens, index: int) -> int:
    if tokens[index:index + 1] != ["pub"]:
        return index
    return _group_end(tokens, index + 1) + 1 if tokens[index + 1:index + 2] == ["("] else index + 1


def _fn_start(tokens: Tokens, index: int) -> int | None:
    while index < len(tokens) and tokens[index] in {"async", "unsafe", "const", "extern"}:
        if tokens[index] == "extern" and tokens[index + 1:index + 2] and tokens[index + 1].startswith('"'):
            index += 1
        index += 1
    return index if tokens[index:index + 1] == ["fn"] else None


def _angle_end(tokens: Tokens, index: int) -> int:
    depth = 0
    while index < len(tokens):
        token = tokens[index]
        if token in GROUPS:
            index = _group_end(tokens, index)
        elif token == "<":
            depth += 1
        elif token == ">" and tokens[index - 1] != "-":
            depth -= 1
            if depth == 0:
                return index
        index += 1
    raise ValueError("unclosed Rust generic parameters")


def _signature_items(tokens: Tokens) -> list[Tokens]:
    """Use the shared comma splitter, shielding generic lists as balanced groups."""
    masked = tokens.copy()
    index = 0
    while index < len(tokens):
        if tokens[index] in GROUPS:
            index = _group_end(tokens, index)
        elif tokens[index] == "<":
            end = _angle_end(tokens, index)
            masked[index], masked[end] = "[", "]"
            index = end
        index += 1
    items = []
    index = 0
    for item in _items(masked):
        items.append(tokens[index:index + len(item)])
        index += len(item) + 1
    return items


def _generic_names(tokens: Tokens) -> set[str]:
    names = set()
    for item in _signature_items(tokens):
        if item[:1] == ["'"]:
            continue
        if item[:1] == ["const"]:
            item = item[1:]
        if not item or not IDENT.fullmatch(item[0]) or "=" in item:
            raise ValueError("unsupported generic parameter or implicit generic default")
        names.add(item[0])
    return names


def _end_item(tokens: Tokens, index: int, *, block: bool) -> int:
    while index < len(tokens):
        if tokens[index] == ";":
            return index
        if block and tokens[index] == "{":
            return index
        if tokens[index] in GROUPS:
            index = _group_end(tokens, index)
        index += 1
    raise ValueError("unterminated Rust module item")


def _direct_positions(tokens: Tokens) -> list[int]:
    positions = []
    index = 0
    while index < len(tokens):
        positions.append(index)
        index = _group_end(tokens, index) + 1 if tokens[index] in GROUPS else index + 1
    return positions


@dataclass
class Function:
    name: str
    attrs: list[Tokens]
    generics: Tokens
    params: Tokens
    body: Tokens
    generated_by: str | None = None


@dataclass(frozen=True)
class Registration:
    path: RustPath
    dispatch_name: str | None = None


def _dispatch_entry(item: Tokens) -> Registration:
    name = None
    if item[-3:-1] == ["=", ">"]:
        name = _wire_name(item[-1], "desktop dispatch alias must be one literal wire name")
        item = item[:-3]
    path = _path(item)
    if path[0] == "":
        raise ValueError("bounded desktop dispatch requires a relative Rust command path")
    return Registration(path, name or path[-1])


def _function(tokens: Tokens, index: int, attrs: list[Tokens]) -> tuple[Function, int]:
    name = tokens[index + 1]
    index += 2
    generics = []
    if tokens[index:index + 1] == ["<"]:
        end = _angle_end(tokens, index)
        generics, index = tokens[index + 1:end], end + 1
    if not IDENT.fullmatch(name) or tokens[index:index + 1] != ["("]:
        raise ValueError(f"unsupported Rust function declaration: {name}")
    end = _group_end(tokens, index)
    params = tokens[index + 1:end]
    start = _end_item(tokens, end + 1, block=True)
    if tokens[start] != "{":
        return Function(name, attrs, generics, params, []), start + 1
    end = _group_end(tokens, start)
    return Function(name, attrs, generics, params, tokens[start + 1:end]), end + 1


def _use_paths(tokens: Tokens, prefix: RustPath = ()) -> list[tuple[str, RustPath]]:
    if "{" in tokens:
        start = tokens.index("{")
        end = _group_end(tokens, start)
        if end != len(tokens) - 1 or (start and tokens[start - 1] != "::"):
            raise ValueError("unsupported grouped Rust use")
        parent = prefix + (_path(tokens[:start - 1]) if start > 1 else ("",) if start else ())
        return [binding for item in _items(tokens[start + 1:end]) for binding in _use_paths(item, parent)]
    alias = None
    if "as" in tokens:
        pos = tokens.index("as")
        if pos + 2 != len(tokens) or not IDENT.fullmatch(tokens[-1]):
            raise ValueError("unsupported Rust use alias")
        alias, tokens = tokens[-1], tokens[:pos]
    if tokens[-1:] == ["*"]:
        parent = prefix + (_path(tokens[:-2]) if len(tokens) > 1 else ())
        return [("*", parent)]
    parts = _path(tokens)
    target = prefix + (parts[:-1] if parts[-1] == "self" and prefix else parts)
    return [(alias or target[-1], target)]


@dataclass
class Module:
    names: RustPath
    file: Path
    directory: Path
    inline: bool
    functions: dict[str, list[Function]] = field(default_factory=lambda: defaultdict(list))
    modules: dict[str, list[tuple[list[Tokens], Tokens | None]]] = field(default_factory=lambda: defaultdict(list))
    uses: dict[str, list[RustPath]] = field(default_factory=lambda: defaultdict(list))
    aliases: dict[str, list[Tokens]] = field(default_factory=lambda: defaultdict(list))
    constants: dict[str, list[tuple[list[Tokens], Tokens]]] = field(default_factory=lambda: defaultdict(list))
    symbols: set[str] = field(default_factory=set)
    macros: dict[str, list[Tokens]] = field(default_factory=lambda: defaultdict(list))
    unreviewed_macro_source: bool = False


def _operation_literal(module: Module, name: str) -> str:
    attrs, declaration = _one(module.constants.get(name, []), f"conversation operation constant {name}")
    if attrs or len(declaration) != 5 or declaration[:4] != [":", "&", "str", "="]:
        raise ValueError("conversation operation must use an unconditional local &str constant")
    return declaration[-1]


def _guarded_operation(module: Module, label: str, command: str, argument: str) -> None:
    if label == "conversation" and IDENT.fullmatch(argument):
        if argument in module.uses:
            # Only the attachment picker shares its operation with the native ingress.
            # check_guarded_macro verifies the exact declaration in the exporting module.
            if (command == "conversation_framework_attachment_select" and argument == "WORKBENCH_SELECT"
                    and module.uses[argument] == [("crate", "conversation_attachment_ingress", argument)]
                    and argument not in module.constants):
                return
            raise ValueError(f"imported conversation operation {argument} requires owner dispatch review")
        argument = _operation_literal(module, argument)
    if not re.fullmatch(r'"[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+"', argument):
        raise ValueError(f"unsupported {label} operation literal")
    operation = argument[1:-1]
    if label == "conversation":
        if not operation.startswith(("conversation.framework.", "llm.interactive.")):
            raise ValueError("unsupported conversation operation namespace")
        if command != operation.replace(".", "_"):
            raise ValueError("conversation command and owner operation do not match")
    elif (operation not in SETTINGS_OPERATIONS
          or command != operation.replace("llm.management.", "llm.workbench.").replace(".", "_")):
        raise ValueError(f"unsupported settings owner operation {operation}; owner dispatch review required")


def _guarded_invoke_body(label: str) -> Tokens:
    # These are only the two audited desktop-owner adapters, not a general Rust macro allowlist.
    error_namespace = "conversation.framework" if label == "conversation" else "llm.workbench.settings"
    authenticate = '''
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    '''
    owner = ENSURE_WORKBENCH_OWNER if label == "conversation" else ""
    route = CONVERSATION_OWNER_ROUTE if label == "conversation" else SETTINGS_OWNER_ROUTE
    renderer = '''|| (operation.starts_with("conversation.framework.project.plugin.pages.")
        || operation.starts_with("conversation.framework.design.")
        || operation == LIST_CITATIONS) && !crate::ipc_caller::is_main_renderer(&webview)''' if label == "conversation" else ""
    link = '''if operation == RESOLVE_SESSION_LINK && !request.payload.get("link").and_then(Value::as_str)
        .is_some_and(|link| !link.is_empty() && link.len() <= 4096)
        { return Err("conversation.framework.session_link_invalid"); }''' if label == "conversation" else ""
    return _tokens(f'''
        if webview.label() != "main" {renderer} {{ return Err("{error_namespace}.local_owner_required"); }}
        request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != operation || !request.payload.is_object() {{
            return Err("desktop.invalid_command_name");
        }}
        {link}
        tauri::async_runtime::spawn_blocking(move || {{
            {authenticate}
            {owner}
            let trace = request.trace.child(crate::ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
            identity.check_interconnect_scope(&scope)?;
            {route}
            identity.check_interconnect_scope(&scope)?;
            CommandResponseEnvelope::succeeded(trace, request.command_id, value)
                .map_err(|_| "desktop.response_envelope_unavailable")
        }}).await.map_err(|_| "{error_namespace}.worker_unavailable")?
    ''')


def _command_macro(module: Module, invocations: list[Tokens], name: str, operation_fragment: str, label: str) -> None:
    description = f"{label} command macro"
    rules = _one(module.macros.get(name, []), description)
    if rules[:1] != ["("]:
        raise ValueError(f"unsupported {description} matcher")
    end = _group_end(rules, 0)
    matcher = _items(rules[1:end])
    if (len(matcher) != 2 or any(
        len(item) != 4 or item[0] != "$" or not IDENT.fullmatch(item[1]) or item[2:] != [":", fragment]
        for item, fragment in zip(matcher, ("ident", operation_fragment), strict=True)
    ) or matcher[0][1] == matcher[1][1] or rules[end + 1:end + 4] != ["=", ">", "{"]):
        raise ValueError(f"unsupported {description} matcher")
    start = end + 3
    end = _group_end(rules, start)
    if rules[end + 1:] not in ([], [";"]):
        raise ValueError(f"{description} must have one explicit arm")
    template = rules[start + 1:end]
    for call in invocations:
        args = _items(call)
        if len(args) != 2 or len(args[0]) != 1 or not IDENT.fullmatch(args[0][0]) or len(args[1]) != 1:
            raise ValueError(f"unsupported {label} command invocation")
        if label == "planning":
            if not args[1][0].startswith('"'):
                raise ValueError("unsupported planning command invocation")
        else:
            _guarded_operation(module, label, args[0][0], args[1][0])
        values = {item[1]: arg[0] for item, arg in zip(matcher, args, strict=True)}
        expansion = []
        index = 0
        while index < len(template):
            if template[index] == "$":
                if index + 1 >= len(template) or template[index + 1] not in values:
                    raise ValueError(f"unsupported {description} substitution")
                index += 1
                expansion.append(values[template[index]])
            else:
                expansion.append(template[index])
            index += 1
        attrs, index = _attrs(expansion, 0)
        start = _fn_start(expansion, _visibility(expansion, index))
        if start is None:
            raise ValueError(f"{description} does not expand to a function")
        function, end = _function(expansion, start, attrs)
        if end != len(expansion) or function.name != args[0][0]:
            raise ValueError(f"{description} must generate one named function")
        if label != "planning":
            if (function.attrs != [["tauri", "::", "command"]]
                    or expansion[index:start] != _tokens("pub(crate) async") or function.generics
                    or _signature_items(function.params) != _signature_items(_tokens(GUARDED_COMMAND_PARAMETERS))
                    or function.body != _tokens(f"invoke(app, webview, request, {args[1][0]}).await")):
                raise ValueError(f"{description} must only delegate to the authenticated invoke")
            function.generated_by = name
        module.functions[function.name].append(function)


def _item_macro_at(tokens: Tokens, index: int) -> bool:
    if tokens[index:index + 1] == ["::"]:
        index += 1
    while index < len(tokens) and IDENT.fullmatch(tokens[index]):
        if tokens[index + 1:index + 2] == ["!"]:
            return True
        if tokens[index + 1:index + 2] != ["::"]:
            break
        index += 2
    return False


def _scan(module: Module, tokens: Tokens) -> None:
    index = 0
    invocations = []
    guarded = GUARDED_COMMAND_MACROS.get(module.names)
    macro = guarded or (("command", "literal", "planning") if module.names == ("planning",) else None)
    while index < len(tokens):
        attrs, index = _attrs(tokens, index)
        index = _visibility(tokens, index)
        if index == len(tokens):
            break
        if tokens[index] == ";":
            index += 1
            continue
        start = _fn_start(tokens, index)
        if start is not None:
            function, index = _function(tokens, start, attrs)
            module.functions[function.name].append(function)
            continue
        kind = tokens[index]
        if not module.names and ((kind != "macro_rules" and _item_macro_at(tokens, index))
                or any(attr[:1] == ["macro_use"] for attr in attrs)):
            module.unreviewed_macro_source = True
        if kind == "mod":
            if guarded and any(attr[:1] == ["macro_use"] for attr in attrs):
                raise ValueError(f"unsupported macro import in the {guarded[2]} command module")
            name, delimiter = tokens[index + 1:index + 3]
            if delimiter not in (";", "{"):
                raise ValueError(f"unsupported Rust module {name}")
            end = _group_end(tokens, index + 2) if delimiter == "{" else index + 2
            module.modules[name].append((attrs, tokens[index + 3:end] if delimiter == "{" else None))
        elif kind == "use":
            end = _end_item(tokens, index + 1, block=False)
            for name, target in _use_paths(tokens[index + 1:end]):
                if name != "_":
                    module.uses[name].append(target)
        elif kind == "macro_rules":
            if tokens[index + 1:index + 2] != ["!"] or tokens[index + 3] not in GROUPS:
                raise ValueError("unsupported Rust macro definition")
            end = _group_end(tokens, index + 3)
            name = tokens[index + 2]
            if guarded and name == guarded[0] and attrs:
                raise ValueError(f"unsupported attributed {guarded[2]} command macro definition")
            if not module.names and name in DESKTOP_DISPATCH_MACROS and (attrs or "main" in module.functions):
                raise ValueError("desktop dispatch macros must be unconditional root bindings before main")
            module.macros[name].append(tokens[index + 4:end])
        elif macro and tokens[index:index + 2] == [macro[0], "!"]:
            if guarded and (attrs or not module.macros.get(macro[0])):
                raise ValueError(f"{macro[2]} command requires an unconditional prior local macro definition")
            end = _group_end(tokens, index + 2)
            invocations.append(tokens[index + 3:end])
        elif tokens[index:index + 2] == ["include", "!"]:
            raise ValueError("unsupported module-level include! in desktop command source")
        elif guarded and _item_macro_at(tokens, index):
            raise ValueError(f"unsupported module-level macro in the {guarded[2]} command module")
        else:
            if kind in {"type", "const", "static"} or tokens[index:index + 2] == ["extern", "crate"]:
                end = _end_item(tokens, index + 1, block=False)
                if kind == "type":
                    module.aliases[tokens[index + 1]].append(tokens[index + 2:end])
                elif kind == "const":
                    module.constants[tokens[index + 1]].append((attrs, tokens[index + 2:end]))
                elif tokens[index + 1:index + 2] == ["crate"]:
                    for name, target in _use_paths(["::", *tokens[index + 2:end]]):
                        module.uses[name].append(target)
            else:
                if kind in {"struct", "enum", "union", "trait"}:
                    module.symbols.add(tokens[index + 1])
                end = _end_item(tokens, index, block=True)
                if tokens[end] == "{":
                    end = _group_end(tokens, end)
        index = end + 1
    if invocations and macro:
        _command_macro(module, invocations, *macro)


def _one(values: list, what: str):
    if len(values) != 1:
        raise ValueError(f"expected one {what}, found {len(values)}")
    return values[0]


class DesktopCallers:
    def __init__(self, source: Path):
        self.source = source.resolve()
        self.modules: dict[RustPath, Module] = {}
        self.externals = {"tauri", "std", "core", "alloc"}
        cargo = self.source.parent / "Cargo.toml"
        if cargo.is_file():
            manifest = tomllib.loads(cargo.read_text(encoding="utf-8"))
            for scope in [manifest, *manifest.get("target", {}).values()]:
                self.externals.update(name.replace("-", "_") for name in scope.get("dependencies", {}))

    def module(self, names: RustPath) -> Module:
        if names in self.modules:
            return self.modules[names]
        if not names:
            file = self.source / "main.rs"
            directory, body = self.source, None
        else:
            parent = self.module(names[:-1])
            name = names[-1]
            attrs, body = _one(parent.modules.get(name, []), f"module declaration for {'::'.join(names)}")
            if any(not attr or attr[0] not in {"cfg", "path", "allow", "doc"} for attr in attrs):
                raise ValueError(f"unsupported module attribute for {'::'.join(names)}")
            hints = [attr for attr in attrs if attr[:1] == ["path"]]
            if hints:
                hint = _one(hints, f"path attribute for {'::'.join(names)}")
                if body is not None or hint[:2] != ["path", "="] or len(hint) != 3:
                    raise ValueError(f"unsupported path attribute for {'::'.join(names)}")
                location = json.loads(hint[2])
                if not isinstance(location, str):
                    raise ValueError("Rust module path must be a string")
                file = (parent.directory if parent.inline else parent.file.parent) / location
                directory = file.parent
            elif body is not None:
                file, directory = parent.file, parent.directory / name
            else:
                directory = parent.directory / name
                file = _one(
                    [path for path in (directory.with_suffix(".rs"), directory / "mod.rs") if path.is_file()],
                    f"source file for {'::'.join(names)}",
                )
        if not file.resolve().is_relative_to(self.source):
            raise ValueError("Rust module file leaves the desktop source root")
        module = Module(names, file, directory, body is not None)
        _scan(module, _tokens(file.read_text(encoding="utf-8")) if body is None else body)
        self.modules[names] = module
        return module

    def _resolve(
        self, scope: RustPath, path: RustPath, seen: frozenset = frozenset(), *, ignore_use: str = "",
    ) -> RustPath | None:
        if not path:
            return ("crate", *scope)
        if path[0] == "":
            return path[1:] if len(path) > 1 and path[1] in self.externals else None
        if path[0] == "crate":
            return self._member((), path[1:], seen)
        if path[0] == "self":
            return self._member(scope, path[1:], seen)
        if path[0] == "super":
            return self._resolve(scope[:-1], path[1:], seen) if scope else None
        known = self._member(scope, path, seen, ignore_use=ignore_use)
        return known or (path if path[0] in self.externals else None)

    def _member(
        self, scope: RustPath, path: RustPath, seen: frozenset, *, ignore_use: str = "",
    ) -> RustPath | None:
        if not path:
            return ("crate", *scope)
        key = (scope, path, ignore_use)
        if key in seen:
            return None
        if len(seen) >= 64:
            raise ValueError("unsupported or cyclic Rust binding chain")
        seen = seen | {key}
        module = self.module(scope)
        head, tail = path[0], path[1:]
        if head in module.uses and head != ignore_use:
            target = _one(module.uses[head], f"import for {head}")
            if target and target[0] == head:
                return self._resolve(scope, target + tail, seen, ignore_use=head)
            return self._resolve(scope, target + tail, seen)
        if head in module.modules:
            return self._member(scope + (head,), tail, seen)
        if head in module.functions or head in module.aliases or head in module.symbols or head in module.macros:
            if tail:
                raise ValueError(f"unsupported associated Rust path: {'::'.join(path)}")
            return ("crate", *scope, head)
        matches = set()
        for glob in module.uses.get("*", []):
            parent = self._resolve(scope, glob, seen)
            if parent is None or parent[0] != "crate":
                raise ValueError(f"unsupported glob while resolving {'::'.join(path)}")
            if candidate := self._member(parent[1:], path, seen):
                matches.add(candidate)
        return _one(list(matches), f"glob binding for {'::'.join(path)}") if matches else None

    def registrations(self, *, require_bounded_dispatch: bool = False) -> list[Registration]:
        root = self.module(())
        main = _one(root.functions.get("main", []), "desktop main function")
        calls = [index for index in range(len(main.body)) if main.body[index:index + 2] == ["invoke_handler", "("]]
        start = _one(calls, "desktop invoke_handler call")
        direct = _direct_positions(main.body)
        if start not in direct or main.body[start - 1:start] != ["."]:
            raise ValueError("unsupported nested or indirect desktop invoke_handler call")
        if any(main.body[index] in {"use", "fn", "mod", "type", "extern", "macro_rules"} for index in direct):
            raise ValueError("unsupported local Rust binding in desktop main registration scope")
        end = _group_end(main.body, start + 1)
        call = main.body[start + 2:end]
        if call[:3] == [DESKTOP_DISPATCH, "!", "["] and _group_end(call, 2) == len(call) - 1:
            self.check_dispatcher(root)
            entries = [_dispatch_entry(item) for item in _items(call[3:-1])]
        elif (not require_bounded_dispatch and call[:5] == ["tauri", "::", "generate_handler", "!", "["]
              and _group_end(call, 4) == len(call) - 1):
            entries = [Registration(_path(item)) for item in _items(call[5:-1])]
        else:
            raise ValueError("desktop invoke_handler must use one explicit bounded desktop_invoke_handler! list")
        if self._resolve((), ("tauri", "generate_handler")) != ("tauri", "generate_handler"):
            raise ValueError("desktop registration macro does not resolve to Tauri")
        if not entries:
            raise ValueError("desktop command registration is empty")
        return entries

    def check_dispatcher(self, root: Module) -> None:
        # Parsing only the list would let a different macro silently route the same names elsewhere.
        if root.unreviewed_macro_source or root.uses.get("*") or self._resolve((), ("stringify",)) is not None:
            raise ValueError("desktop dispatch macro bindings may not be shadowed")
        for name, body in DESKTOP_DISPATCH_MACROS.items():
            if name in root.uses or self._resolve((), (name,)) != ("crate", name):
                raise ValueError(f"desktop dispatch macro binding is not local: {name}")
            if _one(root.macros.get(name, []), f"desktop dispatch macro {name}") != _tokens(body):
                raise ValueError(f"desktop dispatch macro must retain its bounded Tauri forwarding: {name}")

    def command(self, path: RustPath) -> tuple[RustPath, Function, str]:
        target = self._resolve((), path)
        if target is None or target[0] != "crate" or len(target) < 2:
            raise ValueError("unresolved desktop command registration")
        scope, name = target[1:-1], target[-1]
        function = _one(self.module(scope).functions.get(name, []), f"command definition for {name}")
        wire_names = []
        for attr in function.attrs:
            if attr[:1] and attr[0] in {"cfg", "allow", "warn", "deny", "expect", "doc", "deprecated"}:
                if attr == ["cfg", "(", "test", ")"]:
                    raise ValueError("test-only function registered in desktop main")
                continue
            options = attr.index("(") if "(" in attr else len(attr)
            resolved = self._resolve(scope, _path(attr[:options]))
            if resolved != ("tauri", "command"):
                raise ValueError(f"unsupported attribute on registered command: {' '.join(attr)}")
            # generate_handler uses the Rust path to find the wrapper, not as its wire name.
            wire_names.append(_tauri_rename(attr[options:]) if options < len(attr) else name)
        if len(wire_names) != 1:
            raise ValueError("registered function must have exactly one Tauri command attribute")
        return scope, function, wire_names[0]

    def forbidden_types(
        self, scope: RustPath, tokens: Tokens, generics: set[str], visited: frozenset[RustPath] = frozenset(),
    ) -> set[str]:
        forbidden = set()
        for path in _type_paths(tokens):
            if path[0] in generics:
                if len(path) != 1:
                    raise ValueError("unsupported associated type from a command generic")
                continue
            target = self._resolve(scope, path)
            if target is None:
                if len(path) == 1 and path[0] in PRELUDE:
                    continue
                raise ValueError(f"unresolved parameter type {'::'.join(path)}")
            if target[0] != "crate":
                if target[-1] in WINDOW_TYPES:
                    forbidden.add(target[-1])
                continue
            owner = self.module(target[1:-1])
            alias = target[-1]
            if alias not in owner.aliases:
                continue
            if target in visited:
                raise ValueError(f"cyclic parameter type alias {'::'.join(target)}")
            declaration = _one(owner.aliases[alias], f"type alias {alias}")
            start = 0
            generic_names = set()
            if declaration[:1] == ["<"]:
                end = _angle_end(declaration, 0)
                generic_names = _generic_names(declaration[1:end])
                start = end + 1
            if declaration[start:start + 1] != ["="]:
                raise ValueError(f"unsupported parameter type alias {alias}")
            forbidden.update(self.forbidden_types(
                owner.names, declaration[start + 1:], generic_names, visited | {target},
            ))
        return forbidden

    def check_live2d(self, function: Function, arguments: list[tuple[str, Tokens]]) -> None:
        window = _one([tokens for name, tokens in arguments if name == "window"], "Live2D window parameter")
        target = self._resolve(("live2d",), _path(window))
        if target is None or target[0] != "tauri" or target[-1] != "WebviewWindow":
            raise ValueError("Live2D exception requires the independent WebviewWindow")
        scope = self.module(("live2d",))
        for label, literal in LABELS.items():
            attrs, declaration = _one(scope.constants.get(label, []), f"Live2D label {label}")
            if attrs or label in scope.uses or declaration != _tokens(f': &str = "{literal}"'):
                raise ValueError(f"Live2D independent label changed: {label}")
        if self._resolve(scope.names, ("matches",)) is not None or "matches" in self.module(()).macros:
            raise ValueError("Live2D independent guard macro is shadowed")
        if self._resolve(scope.names, ("Err",)) is not None:
            raise ValueError("Live2D independent guard rejection is shadowed")
        for name, expected in GUARD_HELPERS.items():
            helper = _one(scope.functions.get(name, []), f"Live2D guard {name}")
            if name in scope.uses or helper.attrs or helper.params != _tokens("label: &str") or helper.body != _tokens(expected):
                raise ValueError(f"Live2D independent guard changed: {name}")
        condition, error = WINDOW_GUARDS[function.name]
        prefix = _tokens(f'if {condition} {{ return Err("{error}"); }}')
        shadowable = set(LABELS) | set(GUARD_HELPERS) | {"matches", "Err"}
        if (function.body[:len(prefix)] != prefix
                or any(token in {"use", "fn", "const", "static", "macro_rules"} for token in function.body)
                or shadowable.intersection(name for name, _ in arguments)):
            raise ValueError("Live2D exception must retain its leading independent-window rejection guard")

    def check_guarded_macro(self, scope: RustPath, macro: str) -> None:
        expected_macro, _, label = GUARDED_COMMAND_MACROS[scope]
        module = self.module(scope)
        if macro != expected_macro or macro in module.uses or module.uses.get("*"):
            raise ValueError(f"{label} command macro binding is not exclusively local")
        expected_bindings = {
            "AppHandle": ("tauri", "AppHandle"),
            "Manager": ("tauri", "Manager"),
            "tauri::Webview": ("tauri", "Webview"),
            "tauri::async_runtime::spawn_blocking": ("tauri", "async_runtime", "spawn_blocking"),
            "CommandEnvelope": ("yichen_contracts", "CommandEnvelope"),
            "CommandResponseEnvelope": ("yichen_contracts", "CommandResponseEnvelope"),
            "Value": ("serde_json", "Value"),
            "json": ("serde_json", "json"),
            "invoke": ("crate", *scope, "invoke"),
            "DesktopIdentityState": ("crate", "auth", "DesktopIdentityState"),
            "DesktopLlmWorkbenchState": ("crate", "llm_workbench", "DesktopLlmWorkbenchState"),
            "Err": None,
        }
        if label == "conversation":
            expected_bindings.update({
                "identity_payload": ("crate", *scope, "identity_payload"),
                "ConversationAttachmentIngress": ("crate", "conversation_attachment_ingress", "ConversationAttachmentIngress"),
                "object_id": ("crate", *scope, "object_id"),
                "project_plugin": ("crate", *scope, "project_plugin"),
                "computer_use": ("crate", *scope, "computer_use"),
                "Some": None, "None": None, "env": None, "matches": None,
                "AuthenticatedInterconnectScope": ("crate", "auth", "AuthenticatedInterconnectScope"),
                "Ok": None,
            })
            ingress = self.module(("conversation_attachment_ingress",))
            if (module.uses.get("WORKBENCH_SELECT") != [("crate", "conversation_attachment_ingress", "WORKBENCH_SELECT")]
                    or "WORKBENCH_SELECT" in module.constants or "WORKBENCH_SELECT" in ingress.uses
                    or _operation_literal(ingress, "WORKBENCH_SELECT") != '"conversation.framework.attachment.select"'):
                raise ValueError("attachment picker must use the reviewed native ingress constant")
            for key, expected in (("LIST_CITATIONS", "citations.list"), ("COPY_SESSION_LINK", "session.link.copy"),
                                  ("RESOLVE_SESSION_LINK", "session.link.resolve")):
                if key in module.uses or _operation_literal(module, key) != f'"conversation.framework.{expected}"':
                    raise ValueError("conversation guard operation binding changed")
            payload = _one(module.functions.get("identity_payload", []), "conversation identity_payload helper")
            if (payload.attrs or payload.generics or _signature_items(payload.params) != _signature_items(_tokens(
                    "scope: &AuthenticatedInterconnectScope, operation: &str, payload: Value"))
                    or payload.body != _tokens(CONVERSATION_IDENTITY_PAYLOAD)):
                raise ValueError("conversation route must build identity from the authenticated native scope")
        else:
            expected_bindings["DesktopBeichenState"] = ("crate", "beichen", "DesktopBeichenState")
            expected_bindings.update({"registered_chat_models": ("crate", *scope, "registered_chat_models"),
                                      "format": None, "Some": None, "matches": None})
            catalog = _one(module.functions.get("registered_chat_models", []), "registered chat model projection")
            if (catalog.attrs or catalog.generics
                    or _signature_items(catalog.params) != _signature_items(_tokens("snapshot: &Value"))
                    or catalog.body != _tokens(SETTINGS_CHAT_CATALOG)):
                raise ValueError("settings must project registered chat models from the native catalog")
        for spelling, target in expected_bindings.items():
            if self._resolve(scope, tuple(spelling.split("::"))) != target:
                raise ValueError(f"{label} authenticated dispatch binding changed: {spelling}")
        for name in ("env", "matches", "json") if label == "conversation" else ("format", "matches", "json"):
            if name in self.module(()).macros:
                raise ValueError(f"{label} authenticated dispatch macro is shadowed: {name}")
        invoke = _one(module.functions.get("invoke", []), f"{label} authenticated invoke")
        parameters = _tokens(GUARDED_COMMAND_PARAMETERS + ", operation: &'static str")
        if (invoke.attrs or invoke.generics or _signature_items(invoke.params) != _signature_items(parameters)
                or invoke.body != _guarded_invoke_body(label)):
            raise ValueError(f"{label} invoke must retain the main Webview and authenticated owner dispatch guards")


def _type_paths(tokens: Tokens) -> list[RustPath]:
    paths = []
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token == "'" and index + 1 < len(tokens) and IDENT.fullmatch(tokens[index + 1]):
            index += 2
            continue
        if token == "mut" or token.isdecimal() or token in {"&", "*", "(", ")", "[", "]", "<", ">", ",", ";"}:
            index += 1
            continue
        if token in {"dyn", "impl", "for", "fn", "unsafe", "extern", "as"}:
            raise ValueError("unsupported opaque or projected parameter type")
        start = index
        if token == "::" and (index == 0 or tokens[index - 1] in {"<", ",", "(", "[", "&"}):
            index += 1
        if index >= len(tokens) or not IDENT.fullmatch(tokens[index]):
            raise ValueError(f"unsupported parameter type: {' '.join(tokens)}")
        index += 1
        while tokens[index:index + 1] == ["::"]:
            index += 2
        paths.append(_path(tokens[start:index]))
    return paths


def _arguments(function: Function) -> list[tuple[str, Tokens]]:
    args = []
    for item in _signature_items(function.params):
        if item[:1] == ["mut"]:
            item = item[1:]
        if len(item) < 3 or item[1] != ":" or not IDENT.fullmatch(item[0]):
            raise ValueError("unsupported registered command parameter pattern")
        args.append((item[0], item[2:]))
    return args


def check_desktop_callers(source: Path = SOURCE, *, require_live2d: bool = True,
                          require_bounded_dispatch: bool = False) -> tuple[int, int, list[str]]:
    checker = DesktopCallers(source)
    registrations = checker.registrations(require_bounded_dispatch=require_bounded_dispatch)
    failures = []
    seen_wire_names = set()
    seen_definitions = set()
    exceptions = set()
    verified_macros = set()
    for registration in registrations:
        path = registration.path
        name = "::".join(path)
        try:
            scope, function, wire_name = checker.command(path)
            if registration.dispatch_name is not None and registration.dispatch_name != wire_name:
                raise ValueError(f"desktop dispatch wire name {registration.dispatch_name} does not match Tauri command {wire_name}")
            definition = (*scope, function.name)
            if wire_name in seen_wire_names or definition in seen_definitions:
                raise ValueError(f"duplicate desktop IPC command registration for wire name {wire_name}")
            seen_wire_names.add(wire_name)
            seen_definitions.add(definition)
            args = _arguments(function)
            generics = _generic_names(function.generics)
            forbidden = {param: types for param, tokens in args if (types := checker.forbidden_types(scope, tokens, generics))}
            if scope == ("live2d",) and function.name in WINDOW_GUARDS:
                exceptions.add(function.name)
                if wire_name != function.name or forbidden != {"window": {"WebviewWindow"}}:
                    raise ValueError("stale or changed exact Live2D window exception")
                checker.check_live2d(function, args)
            elif forbidden:
                detail = ", ".join(f"{arg}: {'/'.join(sorted(types))}" for arg, types in forbidden.items())
                raise ValueError(f"forbidden injected Window/WebviewWindow parameter ({detail}); use the actual tauri::Webview")
            if function.generated_by and (scope, function.generated_by) not in verified_macros:
                checker.check_guarded_macro(scope, function.generated_by)
                verified_macros.add((scope, function.generated_by))
        except (IndexError, OSError, ValueError) as error:
            failures.append(f"{name}: {error}")
    if require_live2d:
        failures.extend(f"live2d::{name}: stale window exception is not registered" for name in sorted(WINDOW_GUARDS.keys() - exceptions))
    return len(registrations), len(exceptions), failures


def main() -> int:
    try:
        commands, exceptions, failures = check_desktop_callers(require_bounded_dispatch=True)
    except (IndexError, OSError, ValueError) as error:
        print(f"FAIL: desktop IPC registration: {error}", file=sys.stderr)
        return 1
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print(f"Desktop IPC caller policy passed for {commands} registered commands ({exceptions} exact Live2D exceptions).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
