from dataclasses import replace

import pytest

from core.yichen_llm_workbench.v2.managed_runtime import (
    ManagedRuntimeError,
    ManagedRuntimeMaterializer,
)
from core.yichen_llm_workbench.v2.management_catalog import ManagedCatalogAuthority
from tests.yichen_llm_workbench.v2.test_managed_runtime import _package_setup


def test_task_package_loan_uses_original_factory_without_catalog_or_attempts(monkeypatch):
    def forbidden(*args, **kwargs):
        raise AssertionError("a temporary loan must not open or mutate the catalog")

    for method in ("__init__", "initialize", "load_snapshot", "apply_mutation"):
        monkeypatch.setattr(ManagedCatalogAuthority, method, forbidden)
    entry, registration, host = _package_setup()
    materializer = ManagedRuntimeMaterializer(tool_package_registrations=(registration,))
    first = materializer.materialize_task_tool_packages(declarations=(entry,))
    second = materializer.materialize_task_tool_packages(declarations=(entry,))

    assert host.describe_calls == 2
    assert first.descriptors == second.descriptors
    assert first.attempt_reservation_profiles == registration.profiles
    for descriptor in first.descriptors:
        ref = descriptor.descriptor_ref
        assert first.backends[ref] is not second.backends[ref]
        authority = descriptor.origin.execution_authority_ref
        assert first.backend_identity_authorities[authority] is not second.backend_identity_authorities[authority]
    with pytest.raises(TypeError):
        first.backends["invented"] = object()


@pytest.mark.parametrize("case", ["empty", "duplicate", "missing", "extra", "disabled"])
def test_task_package_loan_requires_exact_declarations_and_registrations(case):
    entry, registration, _ = _package_setup()
    declarations = (entry,)
    registrations = (registration,)
    if case == "empty":
        declarations = ()
    elif case == "duplicate":
        declarations = (entry, entry)
    elif case == "missing":
        registrations = ()
    elif case == "extra":
        registrations += (replace(registration, entry_ref="another.package"),)
    else:
        declarations = (entry.model_copy(update={"desired_enabled": False}),)
    with pytest.raises(ManagedRuntimeError):
        ManagedRuntimeMaterializer(
            tool_package_registrations=registrations,
        ).materialize_task_tool_packages(declarations=declarations)


@pytest.mark.parametrize("case", ["protocol", "digest", "profile"])
def test_task_package_loan_preserves_original_handshake_and_profile_rejections(case):
    entry, registration, _ = _package_setup(executable=case != "protocol")
    if case == "digest":
        entry = entry.model_copy(update={"package_digest": "0" * 64})
    elif case == "profile":
        registration = replace(registration, profiles=())
    with pytest.raises(ManagedRuntimeError, match="tool_package_"):
        ManagedRuntimeMaterializer(
            tool_package_registrations=(registration,),
        ).materialize_task_tool_packages(declarations=(entry,))
