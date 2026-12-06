"""Native owner preferences and review notes. Nothing here is an execution grant."""

from pathlib import Path
from typing import Literal
from unicodedata import category

from pydantic import Field, field_validator

from core.yichen_llm_workbench.v2.plugins.catalog import MAX_PLUGINS
from core.yichen_llm_workbench.v2.plugins.manifest import PluginPackageError
from core.yichen_llm_workbench.v2.store.store import _PinnedDirectoryAuthority, _read_pinned_regular_file, _write_pinned_regular_file
from .contracts import FrameworkError
from .storage import canonical, digest
from .wire import Digest, PluginPage, StrictModel


GET = "conversation.framework.plugin.environment.get"
UPDATE = "conversation.framework.plugin.environment.update"
OPERATIONS = frozenset({GET, UPDATE})
DECLARATION = "runtime/environment-request.v1.json"
Mode = Literal["sandbox_only", "sandbox_with_host_review"]
Review = Literal["pending", "declined", "noted"]


class _Proposal(StrictModel):
    kind: Literal["computer_environment", "isolated_install"]
    requirement: str = Field(min_length=1, max_length=128)
    reason: str = Field(min_length=1, max_length=512)

    @field_validator("reason", "requirement")
    @classmethod
    def plain_text(cls, value):
        if value.strip() != value or any(category(char).startswith("C") for char in value):
            raise ValueError("invalid display text")
        return value


class _State(StrictModel):
    revision: int = Field(default=0, ge=0, lt=2**53)
    mode: Mode = "sandbox_only"
    review: Review = "pending"


class _Ledger(StrictModel):
    installs: dict[Digest, _State] = Field(default_factory=dict, max_length=MAX_PLUGINS)


class _Change(PluginPage):
    expected_token: Digest
    action: Literal["sandbox_only", "sandbox_with_host_review", "pending", "noted", "declined"]


def _binding(actor, row):
    # Old HTML-only entries have an activation generation but no installation
    # identity. Retiring their preference on disable is safer than guessing.
    return digest([actor.workspace_id, actor.subject_id, row.plugin_id, row.package_digest,
                   row.installation_id or row.activation_id])


def dispatch_environment(plugins, actor, root: Path, operation, payload):
    try:
        req = (_Change if operation == UPDATE else PluginPage).model_validate(payload)
    except ValueError as error:
        raise FrameworkError("request_invalid") from error
    with plugins._owner._guard:
        if operation not in OPERATIONS or not actor.core_admin or plugins._owner._actor() is not actor:
            raise FrameworkError("plugin_access_denied")
        catalog = plugins._state(actor)
        row = catalog.entries.get(req.plugin_id)
        if row is None or row.package_digest != req.expected_digest or not (row.installation_id or row.activation_id):
            raise FrameworkError("plugin_revision_conflict")
        try:
            raw = plugins._catalog.package(row).files.get(DECLARATION)
        except PluginPackageError as error:
            raise FrameworkError(error.code) from error
        proposal = None
        invalid = False
        if raw is not None:
            try:
                if len(raw) > 4096:
                    raise ValueError("oversize")
                proposal = _Proposal.model_validate_json(raw)
            except ValueError:
                invalid = True
        path = root / "plugin-environments.v1.json"
        try:
            ledger = _Ledger.model_validate_json(_read_pinned_regular_file(path, max_bytes=32768))
        except FileNotFoundError:
            ledger = _Ledger()
        except (ValueError, RuntimeError, OSError) as error:
            raise FrameworkError("plugin_data_unavailable") from error
        key = _binding(actor, row)
        state = ledger.installs.get(key, _State())

        def token():
            return digest([key, state.revision])

        if isinstance(req, _Change):
            if req.expected_token != token():
                raise FrameworkError("plugin_revision_conflict")
            if req.action in ("sandbox_only", "sandbox_with_host_review"):
                changed = state.model_copy(update={"mode": req.action})
                if (req.action == "sandbox_only" and proposal and proposal.kind == "computer_environment"
                        and changed.review == "noted"):
                    changed.review = "pending"
            else:
                if proposal is None or (req.action == "noted" and proposal.kind == "computer_environment"
                                        and state.mode == "sandbox_only"):
                    raise FrameworkError("plugin_access_denied")
                changed = state.model_copy(update={"review": req.action})
            if changed != state:
                if state.revision >= 2**53 - 1:
                    raise FrameworkError("plugin_data_unavailable")
                changed.revision += 1
                live = {_binding(actor, entry) for entry in catalog.entries.values()}
                ledger.installs = {k: v for k, v in ledger.installs.items() if k in live}
                ledger.installs[key] = state = changed
                try:
                    with _PinnedDirectoryAuthority((root,), create=False):
                        _write_pinned_regular_file(path, canonical(ledger.model_dump()))
                except (ValueError, RuntimeError, OSError) as error:
                    raise FrameworkError("plugin_result_unknown") from error
        return {"plugin_id": row.plugin_id, "package_digest": row.package_digest, "token": token(),
                "mode": state.mode, "execution": "no_qualified_plugin_runner", "review": state.review,
                "proposal_invalid": invalid, "proposal": proposal.model_dump() if proposal else None}
