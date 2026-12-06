from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[2]
HOST = ROOT / "apps/yichen-desktop/src-tauri/src"


class AiAvatarHostControlSourceTests(unittest.TestCase):
    def test_avatar_surface_only_switches_and_active_snapshot_is_consistent(self):
        source = (HOST / "ai_avatar_control.rs").read_text(encoding="utf-8")
        self.assertNotIn("STATUS_TOOL_ID", source)
        self.assertNotIn('"yichen.ai_avatar.status"', source)
        self.assertIn("assert_eq!(package.tools.len(), 2)", source)
        validation = source.split("fn validate(", 1)[1].split("\n}", 1)[0]
        compact = "".join(validation.split())
        self.assertIn('!self.enabled||self.runtime_phase!="active"', compact)
        self.assertIn("self.selected_mode!=self.effective_mode", compact)
        self.assertIn('self.effective_mode=="off"&&self.control_profile!="off"', compact)

    def test_commands_are_registered_and_use_the_main_authenticated_owner(self):
        source = (HOST / "ai_avatar_control.rs").read_text(encoding="utf-8")
        main = (HOST / "main.rs").read_text(encoding="utf-8")
        for command in (
            "ai_avatar_control_snapshot_report",
            "ai_avatar_control_authorize",
            "ai_avatar_control_ack",
            "ai_avatar_control_release",
        ):
            self.assertIn(f"ai_avatar_control::{command}", main)
            body = source.split(f"fn {command}(", 1)[1].split("\n}", 1)[0]
            self.assertIn("caller: Webview", body)
            self.assertIn("require_owner_window(&caller)?", body)
            self.assertIn("require_scope(&identity", body)
        gate = source.split("fn require_owner_window(", 1)[1].split("\n}", 1)[0]
        self.assertIn("is_main_renderer(caller)", gate)
        self.assertIn("native.personal_workspace_id != workspace", source)
        self.assertIn(".manage(ai_avatar_control_state)", main)

    def test_effect_boundary_uses_current_beichen_hard_authorization(self):
        source = (HOST / "ai_avatar_control.rs").read_text(encoding="utf-8")
        gate = source.split("fn require_effect_permission(", 1)[1].split("\n}", 1)[0]
        self.assertIn("authorize_beichen_effect(HardPermission::SystemSettings)", gate)
        self.assertIn("if !decision.allowed", gate)
        authorize = source.split("fn authorize(", 1)[1].split("\n    }", 1)[0]
        self.assertEqual(authorize.count("Self::validate_claim"), 2)
        self.assertIn("check_permission()?", authorize)
        self.assertIn("pending.claimed = true", authorize)
        self.assertNotIn("tool_auto_approve", source)
        self.assertNotIn("set_beichen_core_enabled", source)
        self.assertNotIn("is_admin", source)

    def test_ticket_scope_revision_cancellation_and_ack_are_fail_closed(self):
        source = (HOST / "ai_avatar_control.rs").read_text(encoding="utf-8")
        for invariant in (
            "const TIMEOUT_MS: u64 = 15_000",
            "pending.request.authority_token != request.authority_token",
            "pending.request.owner_person_id != request.owner_person_id",
            "pending.request.workspace_id != request.workspace_id",
            "current.revision != revision",
            "pending.request.expected_snapshot_revision != revision",
            "Instant::now() < self.expires_at",
            "request.ok && !pending.claimed",
            "snapshot.enabled != enabled",
            ".wait_timeout(inner, duration)",
            '"committed_configuration"',
        ):
            self.assertIn(invariant, source)
        request = source.split("fn run(", 1)[1].split("\n    }", 1)[0]
        self.assertIn("let result = self.state.wait(&request)", request)
        self.assertNotIn("Succeeded", request)
        beichen = (HOST / "beichen.rs").read_text(encoding="utf-8")
        run = beichen.split("pub fn run_conversation(", 1)[1].split("\n    }", 1)[0]
        self.assertTrue(
            "let_avatar_run=self.ai_avatar_control.bind_run(&trace.trace_id,&cancellation)"
            ".map_err(str::to_owned)?;" in "".join(run.split()),
            "Conversation must retain the avatar run lease for its cancellation token",
        )
        cancel = beichen.split("pub fn cancel_conversation(", 1)[1].split("\n    }", 1)[0]
        self.assertTrue(
            "cancellation.2.store(true,Ordering::Release);"
            "self.ai_avatar_control.notify_cancellation();" in "".join(cancel.split()),
            "Conversation cancellation must set the token before waking the avatar waiter",
        )
        dispatch = beichen.split("fn dispatch_tool_gateway(", 1)[1].split("\n}", 1)[0]
        self.assertTrue(
            "gateway.avatar_control.apply_visibility(&mutcurrent_visibility);"
            "letvisibility=&current_visibility;" in "".join(dispatch.split()),
            "The gateway must dispatch with the avatar-filtered visibility",
        )

    def test_projection_is_host_reported_and_separate_from_persistent_settings(self):
        source = (HOST / "workbench_tools.rs").read_text(encoding="utf-8")
        self.assertEqual(source.count('result["ai_avatar_control"] = self.avatar_projection(context)'), 2)
        self.assertIn('app.get_webview("main").filter(is_main_renderer)?', source)
        self.assertIn("native.owner_person_id != context.actor_id", source)
        self.assertIn("unwrap_or(Value::Null)", source)
        control = (HOST / "ai_avatar_control.rs").read_text(encoding="utf-8")
        self.assertNotIn("std::fs", control)
        self.assertNotIn("localStorage", control)
        self.assertNotIn("LIVE2D_IPC_SETTINGS_APPLY", control)

    def test_core_status_is_authenticated_read_only_with_one_revision_snapshot(self):
        credentials = (HOST / "governance_credentials.rs").read_text(encoding="utf-8")
        status = credentials.split("fn governance_beichen_core_status(", 1)[1].split("\n}", 1)[0]
        self.assertIn("authenticated_context(&identity)?", status)
        self.assertIn("store.beichen_core_status()", status)
        self.assertNotIn("verify_installation_root_override", status)
        governance = (ROOT / "crates/yichen-xingshi-runtime/src/governance.rs").read_text(encoding="utf-8")
        query = governance.split("pub fn beichen_core_status(", 1)[1].split("\n    }", 1)[0]
        self.assertIn("SELECT beichen_core_enabled, revision", query)
        self.assertNotIn("UPDATE", query)


if __name__ == "__main__":
    unittest.main()
