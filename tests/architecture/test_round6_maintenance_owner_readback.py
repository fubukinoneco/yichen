"""Bounded maintenance owner review, not sealed-release or online acceptance."""
from __future__ import annotations

import importlib.util
import hashlib
import json
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("maintenance_owner_checker", ROOT / "tools/architecture/check_release_schema_matrix.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)
AUTH_PATH = "apps/yichen-maintenance/src/updates/github.rs"
AUTH_ORIGINAL_SELECTOR = "rust:items:fn.access_token,fn.authorize,fn.reference,fn.refresh_once,fn.store_tokens,fn.token_response,struct.Tokens"
AUTH_REVIEWED_SELECTOR = "rust:items:fn.access_token,fn.authorize,fn.authorize_with_code,fn.reference,fn.refresh_once,fn.store_tokens,fn.token_response,struct.Tokens"
AUTH_ORIGINAL_SHA256 = "56eb762faad2dcb7aa27cbd0de6d15b28eaada112782e131238e460f3b0bb202"
AUTH_Q1_A25_SHA256 = "3306369480f87207aa1150be22d2a8a1f1473333f6c4f754bc79cf0bf20a6a16"

def catalog_sources():
    document = json.loads(CHECKER.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))
    return {source["source_id"]: source for source in document["source_bindings"]}


def function_range(tokens, name):
    starts = [index for index in range(len(tokens) - 1) if tokens[index:index + 2] == ["fn", name]]
    assert len(starts) == 1
    start = starts[0]
    opening = next(index for index in range(start, len(tokens)) if tokens[index] == "{")
    end = CHECKER._group_end(tokens, opening) + 1
    return start - (tokens[start - 1] == "pub"), opening, end


def only_sequence(tokens, sequence):
    matches = [index for index in range(len(tokens) - len(sequence) + 1)
               if tokens[index:index + len(sequence)] == sequence]
    assert len(matches) == 1
    return matches[0]


def reverse_session_fences(body):
    # Reverse only the reviewed network selection, session fences and
    # interruptible wait. Preserve the actual writer and token/marker order.
    def replace(current, previous):
        sequence = CHECKER._rust_tokens(current)
        index = only_sequence(body, sequence)
        body[index:index + len(sequence)] = CHECKER._rust_tokens(previous)

    replace("let client = release_client(context)?;", "let client = download::client()?;")
    replace("ensure_current()?; let device = post", "let device = post")
    replace("""let deadline = Instant::now() + Duration::from_secs(expiry);
            ensure_current()?; show_code(user_code)?;""",
            "show_code(user_code); let deadline = Instant::now() + Duration::from_secs(expiry);")
    replace("wait_for_poll(deadline, interval, &ensure_current)?;", """
            let delay = Duration::from_secs(interval);
            if Instant::now() + delay >= deadline { return Err("maintenance.github.authorization_expired".into()); }
            std::thread::sleep(delay);""")
    replace("""return finish_device_authorization(&ensure_current,
            || verify_scope(&client, &config, &tokens.access_token), || {""",
            "verify_scope(&client, &config, &tokens.access_token)?;")
    replace("Ok(()) });", "return Ok(());")


def test_authorization_display_refactor_recovers_the_exact_original_binding(tmp_path):
    tokens = CHECKER._production_rust_tokens((ROOT / AUTH_PATH).read_text(encoding="utf-8"))
    start, opening, end = function_range(tokens, "authorize")
    wrapper = tokens[start:end]
    callback = only_sequence(wrapper, ["|", "user_code", "|", "{"]) + 3
    notices = wrapper[callback + 1:CHECKER._group_end(wrapper, callback)]
    assert notices.count("println") == 2
    writer_start, writer_opening, writer_end = function_range(tokens, "authorize_with_code")
    body = tokens[writer_opening:writer_end]
    reverse_session_fences(body)
    writer_signature = CHECKER._rust_tokens(
        "fn authorize_with_code(context: &ManagedContext, show_code: impl FnOnce(&str)) -> MaintenanceResult<()> ")
    tokens[writer_start:writer_end] = writer_signature + body
    before_session = tmp_path / "github-before-session-fences.rs"
    before_session.write_text(" ".join(tokens), encoding="utf-8")
    assert CHECKER.source_snapshot(before_session, AUTH_REVIEWED_SELECTOR) == {"sha256": AUTH_Q1_A25_SHA256}
    call = ["show_code", "(", "user_code", ")", ";"]
    at = only_sequence(body, call)
    body[at:at + len(call)] = notices
    original_signature = CHECKER._rust_tokens("pub fn authorize(context: &ManagedContext) -> MaintenanceResult<()> ")
    tokens[start:end] = original_signature + body
    recovered = tmp_path / "github-before-display-callback.rs"
    recovered.write_text(" ".join(tokens), encoding="utf-8")
    assert CHECKER.source_snapshot(recovered, AUTH_ORIGINAL_SELECTOR) == {"sha256": AUTH_ORIGINAL_SHA256}


def test_authorization_binding_covers_the_actual_writer_and_not_only_the_display_wrapper():
    source = catalog_sources()["s0312"]
    assert source["path"] == AUTH_PATH
    assert source["selector"] == AUTH_REVIEWED_SELECTOR
    assert f"s0312|{source['path']}|{source['selector']}" in CHECKER._CATALOG_REQUIRED_SOURCES.splitlines()
    assert CHECKER.source_snapshot(ROOT / source["path"], source["selector"]) == {"sha256": source["sha256"]}


def reverse_detached_model_layout(source):
    # Q1/A25 added the model-bank layout after the handle extraction under review.
    # Keep the browser runtime and the reader itself in the historical projection.
    source = source.replace("RELEASE_MANIFEST, ReleaseFile};", "RELEASE_MANIFEST, unadmitted_tool_local_path};")
    source = source.replace("MaintenanceResult, builtin_models, tree", "MaintenanceResult, tree")
    source = source.replace("        || path == builtin_models::CATALOG\n", "")
    begin = source.index("    reject_install_input_data(root, false)")
    end = source.index("    for entry in std::fs::read_dir(root)", begin)
    source = source[:begin] + "    tree::reject_resource_payload(root)?;\n" + source[end:]
    begin = source.index("    validate_layout_with_models(release, inventory, previous")
    end = source.index("    if previous { release.validate_previous_package()?", begin)
    source = source[:begin] + source[end:]
    begin = source.index("    release.validate_program_directories(")
    end = source.index("    let expected = release.program_files", begin)
    source = source[:begin] + """    if release.maintenance.as_ref().is_some_and(|support| support.schema_version == 3)
        && inventory.directories.iter().any(|path| unadmitted_tool_local_path(path)) {
        return Err("maintenance.unadmitted_tool_local_state".into());
    }
""" + source[end:]
    source = source.replace(".chain(models)", "").replace(".filter(|file| !optional(&file.path))", "")
    source = source.replace(".iter()\n        .map(|file| (file.path.to_lowercase(), file.size_bytes))",
                            ".iter().map(|file| (file.path.to_lowercase(), file.size_bytes))")
    begin = source.index("    validate_layout_with_models(release, &tree::program_shape")
    end = source.index('    crate::installer_upgrade::progress::activity("counting");', begin)
    source = source[:begin] + source[end:]
    return source.replace(
        "validate_layout_with_models(release, &tree::installed_program_inventory(root, installation, true)?, true, &[], detach_legacy_models)?;",
        "validate_layout(release, &tree::program_shape(root, true)?, true)?;",
    )


def test_fast_program_handle_extraction_recovers_exact_r6a01_reader(tmp_path):
    entry = catalog_sources()["s0343"]
    path = ROOT / entry["path"]
    source = path.read_text(encoding="utf-8")
    assert CHECKER.source_snapshot(path, entry["selector"]) == {"sha256": entry["sha256"]}
    assert entry["sha256"] == "a6df68808765575d3d39fa35482c9db32405ce69ced7d43e37c0e33a99116757"
    source = reverse_detached_model_layout(source)
    verify = source.index("pub(crate) fn verify_member(")
    bind = source.index("pub(crate) fn bind_member(", verify)
    body = source.index(" {\n", bind)
    end = source.index("\n}\n", body)
    signature = source[verify:source.index(" {\n", verify)]
    old_body = source[body:end]
    assert old_body.endswith("    Ok(file)")
    old = (source[:verify] + signature + old_body[:-len("Ok(file)")] + "Ok(())" + source[end:]).encode("utf-8")
    assert len(old) == 6711
    assert hashlib.sha256(old).hexdigest() == "748cf267210f84e26e70da1c8970042e1d948551fc98de460c9e5984fc2cd5ec"
    recovered = tmp_path / "fast_program_r6a01.rs"
    recovered.write_bytes(old)
    assert CHECKER.source_snapshot(recovered, "rust:module") == {
        "sha256": "750fc962b2bf9156c6d56a65dd1e0cd87d132d9aeb7e264ce3a0209cf71a0204"
    }


def test_root_handoff_subset_recovers_exact_r6a01_reader(tmp_path):
    entry = catalog_sources()["s0322"]
    path = ROOT / entry["path"]
    source = path.read_text(encoding="utf-8")
    assert CHECKER.source_snapshot(path, entry["selector"]) == {"sha256": entry["sha256"]}
    start = source.index("    fn publication_names(")
    end = source.index("    fn dacl(", start)
    source = source[:start] + source[end:]
    assert source.count("for name in publication_names(candidate) {") == 2
    source = source.replace("for name in publication_names(candidate) {", "for name in std::iter::once(LAUNCHER).chain(ROOT_SCRIPTS) {")
    start = source.index("        let scripts = ROOT_SCRIPTS.map(")
    end = source.index("\n            return Err(UNSAFE.into());", start)
    old_check = ("        if classify(installation, base, candidate, proof)? != (RootState { launcher_replaced: replaced,\n"
                 "            scripts: [replaced; ROOT_SCRIPTS.len()] }) {")
    old = (source[:start] + old_check + source[end:]).encode("utf-8")
    assert len(old) == 12863
    assert hashlib.sha256(old).hexdigest() == "a8a79fb86034a06df201977f78f001bc72d8e8624fc3339f0212e26e1ab71c40"
    recovered = tmp_path / "handoff_r6a01.rs"
    recovered.write_bytes(old)
    assert CHECKER.source_snapshot(recovered, "rust:module") == {
        "sha256": "fa01acd87378eb6b0ba776854889117fa9760c8c6093f8f21866f79004ad9c76"
    }


@pytest.mark.parametrize("source_id,expected_bytes,expected_selector", [
    ("s0404", "fd09eb20fe2d7a73fd48b4e5220d5f03ff850db53a16e690df3515dc8e54f0a2",
     "667325510321564fcd6669b9668316eb44c24820eff3c8f5f60897b07ba88420"),
    ("s0546", "3bc6ead06f5e9a273a402b7314655bb64464bfad61cb99f137d0c95e7941a337",
     "80d444cfe935a7d2343798f844dc92bb08843e601880d26fe751d8b940826440"),
])
def test_frozen_workbench_source_declarations_reverse_only_reviewed_changes(tmp_path, source_id, expected_bytes, expected_selector):
    entry = catalog_sources()[source_id]
    path = ROOT / entry["path"]
    source = path.read_text(encoding="utf-8")
    assert CHECKER.source_snapshot(path, entry["selector"]) == {"sha256": entry["sha256"]}
    if source_id == "s0404":
        start = source.index("def prepare_workbench_v2_configuration(")
        providers = source.index("        providers = roots._channel_cache.providers\n", start)
        web = source.index("        web_snapshot = ", providers)
        source = source[:providers] + "        snapshot = roots._channel_cache.providers.snapshot()\n" + source[web:]
        comment = source.index("        # Staged startup can finish", start)
        names = source.index("        names = NameCatalog.load_managed()", comment)
        source = source[:comment] + "        store.initialize()\n" + source[names:]
    else:
        marker = "        self.tool_arguments_rejected = False\n"
        assert source.count(marker) == 1
        source = source.replace(marker, "", 1)
        settlement = "        settlement = self._settle(session, token, number, usage, disposition, ref)\n"
        start = source.index('            if (interactive_kind == "model" and native_tool_state and wire_options.tool_arguments_rejected')
        end = source.index("            raise terminal_failure\n", start)
        model = source.index("    def _model(")
        at = source.rindex(settlement, model, start)
        source = source[:at] + settlement.replace("settlement = ", "") + source[at + len(settlement):start] + source[end:]
    old = source.encode("utf-8")
    assert hashlib.sha256(old).hexdigest() == expected_bytes
    recovered = tmp_path / path.name
    recovered.write_bytes(old)
    assert CHECKER.source_snapshot(recovered, entry["selector"]) == {"sha256": expected_selector}


def test_transaction_binding_includes_the_effective_signed_entry_and_precommit_path():
    source = catalog_sources()["s0348"]
    assert source["path"] == "apps/yichen-maintenance/src/transaction.rs"
    assert {"enum.UpdateEntry", "fn.inspect_signed_desktop_request", "fn.apply_program_update_deferred",
            "fn.apply_program_update_with_launch", "fn.apply_cold_with_precommit_approval"} <= set(source["selector"].split(":")[-1].split(","))
    assert f"s0348|{source['path']}|{source['selector']}" in CHECKER._CATALOG_REQUIRED_SOURCES.splitlines()
    assert CHECKER.source_snapshot(ROOT / source["path"], source["selector"]) == {"sha256": source["sha256"]}
