from __future__ import annotations

import json
import re
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
CLIENT = ROOT / "apps/yichen-remote-client"
COMMANDS = {
    "client_snapshot", "client_identity_import", "client_identity_unlock", "client_identity_lock",
    "client_source_add", "client_source_connect", "client_source_login", "client_source_disconnect",
    "client_source_forget", "client_account_logout", "client_forum_read", "client_feedback_save",
    "client_conversation_read", "client_conversation_mutate", "client_forum_mutate",
    "client_pixel_room_read", "client_pixel_room_mutate", "client_source_page_refresh",
    "client_server_authorization_manage",
}


def test_remote_client_fixed_broker_matches_bundled_shell_permissions() -> None:
    native = (CLIENT / "frontend/src/native.ts").read_text(encoding="utf-8")
    build = (CLIENT / "src-tauri/build.rs").read_text(encoding="utf-8")
    capability = json.loads((CLIENT / "src-tauri/capabilities/trusted-shell.json").read_text(encoding="utf-8"))
    assert set(re.findall(r'"(client_[a-z_]+)"', native)) == COMMANDS
    assert set(re.findall(r'"(client_[a-z_]+)"', build)) == COMMANDS
    assert capability["windows"] == ["main"]
    assert "remote" not in capability
    assert set(capability["permissions"]) == {"allow-" + command.replace("_", "-") for command in COMMANDS}
    shell = (CLIENT / "src-tauri/src/shell/mod.rs").read_text(encoding="utf-8")
    assert "fn local_url" in shell and ".on_navigation(local_url)" in shell
    assert 'url.host_str() == Some("127.0.0.1")' in shell and "url.port() == Some(1431)" in shell and "cfg!(debug_assertions)" in shell
    config = json.loads((CLIENT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    assert config["app"]["windows"] == []
    assert "object-src 'none'" in config["app"]["security"]["csp"]


def test_remote_client_native_dependency_closure_is_not_a_second_host() -> None:
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    packages = {}
    for member in workspace["workspace"]["members"]:
        manifest = ROOT / member / "Cargo.toml"
        document = tomllib.loads(manifest.read_text(encoding="utf-8"))
        packages[manifest.parent.resolve()] = document
    client = tomllib.loads((CLIENT / "src-tauri/Cargo.toml").read_text(encoding="utf-8"))
    pending = [((CLIENT / "src-tauri").resolve(), client)]
    seen = set()
    while pending:
        directory, document = pending.pop()
        name = document["package"]["name"]
        if name in seen:
            continue
        seen.add(name)
        for dependency in document.get("dependencies", {}).values():
            if isinstance(dependency, dict) and "path" in dependency:
                target = (directory / dependency["path"]).resolve()
                pending.append((target, packages[target]))
    assert seen == {"yichen-remote-client", "yichen-contracts", "yichen-identity", "yichen-interconnect", "yichen-platform-credentials"}
    assert client["features"]["default"] == ["shell"]
    assert client["bin"][0]["required-features"] == ["shell"]


def test_os_credentials_select_pinned_system_backends_without_cleartext_fallback() -> None:
    manifest = tomllib.loads((ROOT / "crates/yichen-platform-credentials/Cargo.toml").read_text(encoding="utf-8"))
    assert set(manifest["dependencies"]) == {"yichen-identity"}
    for platform, features in [
        ("windows", ["windows-native"]), ("macos", ["apple-native"]),
        ("linux", ["sync-secret-service", "crypto-rust"]),
    ]:
        keyring = manifest["target"][f'cfg(target_os = "{platform}")']["dependencies"]["keyring"]
        assert keyring == {"version": "=3.6.1", "default-features": False, "features": features}
    source = (ROOT / "crates/yichen-platform-credentials/src/protected_secret_store.rs").read_text(encoding="utf-8")
    assert "Entry::new_with_credential" in source
    assert "keyring::mock" not in source
    assert "get_default_credential_builder" not in source
    assert "set_secret(secret.expose())" in source
    assert "delete_credential()" not in source.split("pub fn store_replace", 1)[1].split("impl Default", 1)[0]
    assert "Err(unavailable())" in source
