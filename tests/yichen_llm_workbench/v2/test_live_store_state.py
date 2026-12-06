
import pytest

import core.yichen_llm_workbench.v2.store.store as storage
from core.yichen_llm_workbench.v2.store.events import LedgerEvent


def ledger(graph, name, **kwargs):
    root = graph.composition.task_store.data_root
    return storage.ImmutableJsonLedger(
        root / "test-live-ledgers" / name,
        ledger_id=name, ledger_kind="identity",
        trusted_runtime_root=root, **kwargs,
    )


def event(name):
    return LedgerEvent.create(
        event_id=name, event_type="test.live_state.v1", task_execution_id="test-task",
        payload={"value": name}, occurred_at_unix_ms=1,
    )


def append(target, name, sequence=0):
    return target.commit(
        (event(name),), expected_sequence=sequence, expected_generation=0,
        idempotency_key=name, committed_at_unix_ms=1,
    )




























def test_directory_identity_queries_normalize_only_the_requested_path(tmp_path, monkeypatch):
    target = tmp_path / "one" / "two" / "three"
    with storage._PinnedDirectoryAuthority(
        (target,), create=True, borrow_live_epoch=False,
    ) as authority:
        expected = authority.identity_for(target)
        normalized = []
        original = storage.os.path.normcase

        def count(value):
            normalized.append(value)
            return original(value)

        with monkeypatch.context() as patch:
            patch.setattr(storage.os.path, "normcase", count)
            assert authority.holds_identity_for(target)
            assert authority.identity_for(target) == expected
        assert normalized == [str(target), str(target)]
        assert not authority.holds_identity_for(target / "not-pinned")


@pytest.mark.parametrize("release", ["normal", "epoch", "epoch_close_error"])
def test_directory_identity_index_does_not_outlive_handles(tmp_path, monkeypatch, release):
    authority = storage._PinnedDirectoryAuthority(
        (tmp_path,), borrow_live_epoch=False,
    ).__enter__()
    assert authority.holds_identity_for(tmp_path)
    if release == "normal":
        authority.__exit__(None, None, None)
    elif release == "epoch":
        authority._release_live_epoch_hold()
    else:
        close_name = "_close_windows_handle" if storage.os.name == "nt" else "close"
        close_owner = authority if storage.os.name == "nt" else storage.os
        original_close = getattr(close_owner, close_name)

        def close_then_fail(handle):
            original_close(handle)
            raise OSError("injected close acknowledgement failure")

        with monkeypatch.context() as patch:
            patch.setattr(close_owner, close_name, close_then_fail)
            with pytest.raises(OSError, match="acknowledgement"):
                authority._release_live_epoch_hold()
    assert not authority._handles
    assert not authority._held_identity_keys()
    assert not authority.holds_identity_for(tmp_path)
    with pytest.raises(storage.StartupAuthorityError, match="not pinned"):
        authority.identity_for(tmp_path)


def test_failed_directory_entry_clears_partial_identity_index(tmp_path, monkeypatch):
    target = tmp_path / "entry-failure"
    target.mkdir()
    authority = storage._PinnedDirectoryAuthority((target,), borrow_live_epoch=False)
    original = authority._open_directory

    def fail_last(path):
        if path == target:
            assert authority.holds_identity_for(tmp_path)
            raise OSError("injected directory open failure")
        return original(path)

    monkeypatch.setattr(authority, "_open_directory", fail_last)
    with pytest.raises(OSError, match="directory open"):
        authority.__enter__()
    assert not authority._handles
    assert not authority._held_identity_keys()
    assert not authority.holds_identity_for(tmp_path)








