"""Structural activation contracts; no installer or ACL-changing command is run."""
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def test_fresh_install_runtime_acl_preparation_precedes_same_parent_publication():
    text = (ROOT / "apps/yichen-maintenance/src/install.rs").read_text(encoding="utf-8")
    call = text.index("crate::webview2_acl::prepare_managed_runtime(&stage.path, &copied_release)?;")
    assert text.index("copy_private_program(&source, &stage.path, &stage.owner, &original_inventory)?;") < call
    assert text.index("copied_release.verify_program(&stage.path)?;") < call
    assert call < text.index("destination.publish(stage)?;", call)
    assert "self.owner.rename_child_directory(" in text
    archive_call = text.index("crate::webview2_acl::prepare_managed_runtime(&stage.path, archive.release())?;")
    assert text.index("archive.verify_extracted(&stage.path)?;") < archive_call
    assert archive_call < text.index("destination.publish(stage)?;", archive_call)


def test_all_maintenance_updates_prepare_exact_new_slot_before_activation():
    text = (ROOT / "apps/yichen-maintenance/src/transaction.rs").read_text(encoding="utf-8")
    slot = text.index("let slot = {", text.index("let prepared_slot ="))
    call = text.index("crate::webview2_acl::prepare_managed_runtime(&slot, &release)?;", slot)
    assert text.index("release.verify_program(&slot)?;", slot) < call
    assert text.index("source.verify_extracted(&slot)?;", slot) < call
    assert text.index("retention::verify_candidate(session, journal, &slot, &installed)?;", slot) < call
    assert "p17_recovery::create_control_json(&pending_path, &pending)?;" in text[:slot]
    assert call < text.index("?.candidate)?;", slot)


def test_native_public_mutation_is_a_fixed_runtime_batch_not_an_arbitrary_child_acl_api():
    text = (ROOT / "crates/yichen-file-native/src/windows/copied_dacl/appcontainer_rx.rs").read_text(encoding="utf-8")
    compact = "".join(text.split())
    assert "pub fn prepare_fixed_webview2_appcontainer_read_execute(" in text
    assert "pub fn prepare_child_appcontainer" not in text
    assert "if !Self::windows10_appcontainer_rx_required()?" in text
    assert "expected_version[0] < 120" in text
    assert 'self.open_directory(OsStr::new("runtime"))' in compact
    assert 'runtime_parent.open_directory(OsStr::new("webview2"))' in compact
    assert "pe_version(" in text
    assert "GetFinalPathNameByHandleW" in text
    assert "NtSetSecurityObject" in text
    assert "SetNamedSecurityInfo" not in text
    assert "PROTECTED_DACL_SECURITY_INFORMATION" not in text
