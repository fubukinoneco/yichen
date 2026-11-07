"""Current task names are random within the unoccupied role pool."""

from concurrent.futures import ThreadPoolExecutor
import threading
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2.identity_contracts import AgentKind
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog, NamePool
from core.yichen_llm_workbench.v2.task_runtime_kernel import (
    CurrentTaskNamePoolExhausted,
    CurrentTaskProductionKernel,
)


def _kernel():
    kernel = object.__new__(CurrentTaskProductionKernel)
    kernel.configuration = SimpleNamespace(name_catalog=NameCatalog.load_managed())
    kernel._dispatch_lock = threading.RLock()
    kernel._names = {}
    kernel._name_clock = ""
    kernel._name_counter = 0
    return kernel


@pytest.mark.parametrize("child", [False, True])
def test_random_choice_receives_entire_available_role_pool(monkeypatch, child):
    kernel = _kernel()
    pool = NamePool.CHILD if child else NamePool.MAIN
    candidates = kernel.configuration.name_catalog.snapshots_for_allocator(pool=pool)
    observed = []

    def choose_last(available):
        observed.append(tuple(available))
        return available[-1]

    monkeypatch.setattr(
        "core.yichen_llm_workbench.v2.task_runtime_kernel.secrets.choice", choose_last,
    )
    first, identity = kernel._identity("first", namespace="test", child=child)
    second, _ = kernel._identity("second", namespace="test", child=child)

    assert observed == [tuple(candidates), tuple(candidates[:-1])]
    assert first == candidates[-1]
    assert second == candidates[-2]
    assert identity.agent_kind is (AgentKind.CHILD if child else AgentKind.MAIN)
    assert identity.english_name_key == first.english_name_key


def test_concurrent_selection_keeps_names_and_identities_unique():
    kernel = _kernel()
    with ThreadPoolExecutor(max_workers=8) as workers:
        values = list(workers.map(
            lambda index: kernel._identity(f"task-{index}", namespace="test", child=True),
            range(24),
        ))
    assert len({name.english_name_key for name, _ in values}) == 24
    assert len({identity.agent_id for _, identity in values}) == 24


def test_exhaustion_does_not_draw_or_replace_an_occupied_name(monkeypatch):
    kernel = _kernel()
    candidates = kernel.configuration.name_catalog.snapshots_for_allocator(pool=NamePool.CHILD)
    kernel._names = {str(index): (name, None) for index, name in enumerate(candidates)}

    def unexpected_draw(_available):
        pytest.fail("an exhausted pool must not be sampled")

    monkeypatch.setattr(
        "core.yichen_llm_workbench.v2.task_runtime_kernel.secrets.choice", unexpected_draw,
    )
    with pytest.raises(CurrentTaskNamePoolExhausted):
        kernel._identity("overflow", namespace="test", child=True)
    assert len(kernel._names) == len(candidates)
