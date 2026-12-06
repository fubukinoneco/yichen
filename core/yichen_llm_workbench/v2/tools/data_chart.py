"""Intrinsic task-local chart tool; no provider or caller-private publication."""

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import time

from jsonschema import Draft202012Validator, ValidationError

from core.shared.controlled_process import ControlledProcessConfig, ControlledProcessError, ControlledProcessRunner
from core.shared.data_chart_contracts import (
    DOCUMENT_TYPES, document_forms, document_registration_schema, render_input_schema,
)
from ..artifacts import ArtifactEncoding
from ..budget import BudgetLimitVector, ToolAttemptReservationProfile
from ..contracts import ErrorEnvelope, ToolAttemptState, ToolExecutionDisposition, canonical_json_bytes, canonical_sha256
from ..generated_digests import create_with_digests
from ..measurements import MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind
from .data_chart_guidance import read_guide
from .descriptors import (
    ToolAvailabilityState, ToolCancellationSemantics, ToolEffectClass,
    ToolHealthSnapshot, ToolIdempotencySemantics, ToolOriginDescriptor,
    ToolSecurityDescriptor, ToolSourceKind, UnifiedToolDescriptor,
)
from .generic_package_host import GenericPackageBinaryAttachment
from .result_projection import default_tool_output_projection_policy, tool_result_reservation_bytes
from .tool_attempt_records import ToolBackendOutcome


DATA_CHART_DESCRIPTOR_REF = 'workbench.common.data-chart.v1'
DATA_CHART_AUTHORITY_REF = 'workbench.data-chart.execution'
_MANAGEMENT = 'workbench.data-chart.management'
_PERMISSION = 'workbench.data-chart.task-local'
_MAX_PNG = 16 * 1024 * 1024
_MAX_DOCUMENT_PNG = 32 * 1024 * 1024
_MAX_RESULT = 128 * 1024
_TIMEOUT = 600_000


class _DocumentRenderFailure(ValueError):
    def __init__(self, code, diagnostics=()):
        super().__init__('The fixed document renderer rejected the complete original content.')
        self.code = code
        self.diagnostics = tuple(diagnostics)


def _document_failure(text):
    if not isinstance(text, str) or len(text.encode('utf-8')) > 16 * 1024:
        return _DocumentRenderFailure('document/render')
    try:
        value = json.loads(text)
    except (ValueError, RecursionError):
        return _DocumentRenderFailure('document/render')
    code = value.get('code') if isinstance(value, dict) else None
    if code not in {'document/invalid', 'document/integrity', 'document/too-large', 'document/bytes'}:
        return _DocumentRenderFailure('document/render')
    raw = value.get('details', {})
    rows = raw.get('diagnostics', ()) if isinstance(raw, dict) else ()
    diagnostics = []
    if isinstance(rows, list):
        for item in rows[:128]:
            if (isinstance(item, dict) and isinstance(item.get('code'), str)
                    and re.fullmatch(r'document/(object|unsupported-field|array|text|id|type|width|height|duplicate-id|boolean|cell-count|cell-value|source-size|position-axis|empty-source|layout-number|alignment|accent|role|block-bounds|overlap|missing-reference|range|duplicate|order|omission|text-overflow)', item['code'])
                    and isinstance(item.get('path'), str) and len(item['path']) <= 320
                    and re.fullmatch(r'/(?:data(?:/(?:source|paragraphs|position_axis|position|text|id|layout|blocks|ref|refs|paragraph_id|start|end|role|order|x|y|width|height|columns|rows|cells|label|unit|key|font_size|line_height|paragraph_gap|alignment|accent|[0-9]{1,5}))*|id|type)?', item['path'])):
                diagnostics.append({'code': item['code'], 'path': item['path']})
    return _DocumentRenderFailure(code, diagnostics)


def _read_tool_guide(chart_type=None):
    forms = document_forms()
    if chart_type in DOCUMENT_TYPES:
        return {'version': 'fixed-document-v1', 'chart_type': chart_type, 'form': forms[chart_type],
                'registration_schema': document_registration_schema(chart_type),
                'guide': 'Render existing original text only. Source and layout are separate; never rewrite or add headings. Prefer one readable image, at most two pages of one work. Oversized content remains text. Generated artifacts are not automatically sent.'}
    result = read_guide(chart_type)
    if chart_type is None:
        result['document_types'] = [{'type': kind, 'name': form['name'], 'scope': form['notationScope']}
                                    for kind, form in forms.items()]
    return result


def resolve_data_chart_program_root(resource_root, *, frozen=None):
    """Interpret only the trusted source root or fixed workbench bundle layout."""
    resource = Path(resource_root)
    if not resource.is_absolute():
        raise ValueError('Chart resources require an explicit absolute host root.')
    resource = resource.resolve(strict=True)
    if frozen is None:
        frozen = getattr(sys, 'frozen', False)
    if not frozen:
        return resource
    sidecar = resource.parent
    runtime = sidecar.parent
    if (resource.name.casefold() != '_internal'
            or sidecar.name.casefold() != 'llm-workbench-sidecar'
            or runtime.name.casefold() != 'runtime'
            or not (sidecar / 'llm-workbench-sidecar.exe').is_file()):
        raise ValueError('The installed workbench chart resource layout is invalid.')
    return runtime.parent


class FixedChartRenderer:
    def __init__(self, *, program_root, data_root, runner=None):
        self.program_root = Path(program_root).absolute()
        self.root = Path(data_root).absolute() / 'data-chart'
        self.runner = runner or ControlledProcessRunner(ControlledProcessConfig())

    def render(self, registration, *, context):
        payload = canonical_json_bytes({'operation': 'render', 'registration': registration})
        if len(payload) > 1024 * 1024:
            raise ValueError('Chart input exceeds the fixed 1 MiB limit.')
        Draft202012Validator(render_input_schema()).validate({'registration': registration})
        runtime = self.program_root / 'runtime' / 'data-chart'
        helper = runtime / 'yichen-data-chart-renderer.exe'
        if not helper.is_file() or not (runtime / 'node' / 'node.exe').is_file():
            raise ValueError('The bundled fixed chart renderer is unavailable.')
        context.raise_if_cancelled()
        self.root.mkdir(parents=True, exist_ok=True)
        if self.root.is_symlink() or getattr(self.root, 'is_junction', lambda: False)():
            raise ValueError('Chart temporary root must be host-owned.')
        # The shared runner owns the entire fixed helper process chain. Only
        # this invocation's private scratch directory is removed on return.
        with tempfile.TemporaryDirectory(prefix='render-', dir=self.root) as directory:
            work = Path(directory)
            temporary = work / 'temporary'
            temporary.mkdir()
            env = {key: value for key, value in os.environ.items()
                   if key.upper() in {'SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE', 'COMSPEC'}}
            env.update(TEMP=str(temporary), TMP=str(temporary),
                       CHART_TOOLKIT_DATA_ROOT=str(work), CHART_TOOLKIT_RENDERER=str(helper),
                       CHART_TOOLKIT_PROGRAM_ROOT=str(self.program_root), ARCHIFY_UPDATE_CHECK_DISABLED='1')
            result = self.runner.run([str(helper), '--tool-host'], cwd=work,
                timeout_seconds=min(_TIMEOUT, context.remaining_timeout_ms()) / 1000,
                output_limit_bytes=128 * 1024, cancellation_check=context.is_cancelled,
                environment=env, environment_mode='replace', input_bytes=payload)
            if result.exit_code != 0:
                raise ValueError('The fixed renderer rejected the data. Read the selected form and correct it; do not blindly retry.')
            output = json.loads(result.stdout)
            images = output.get('images') if isinstance(output, dict) else None
            if (not isinstance(output, dict) or output.get('status') != 'completed' or not isinstance(images, list)
                    or len(images) != 1 or not isinstance(images[0], dict)):
                raise ValueError('The fixed renderer returned an invalid image receipt.')
            item = images[0]
            relative = item.get('png')
            if (item.get('id') != registration['id'] or not isinstance(relative, str)
                    or re.fullmatch(r'outputs/render-[0-9a-f-]+/' + re.escape(registration['id']) + r'\.png', relative) is None):
                raise ValueError('The chart output escaped its fixed producer scope.')
            path = work
            for segment in relative.split('/'):
                path = path / segment
                if path.is_symlink() or getattr(path, 'is_junction', lambda: False)():
                    raise ValueError('Chart output links are not allowed.')
            if not path.is_file() or path.stat().st_nlink != 1 or not 32 <= path.stat().st_size <= _MAX_PNG:
                raise ValueError('The chart output is missing or exceeds the attachment limit.')
            data = path.read_bytes()
            if not data.startswith(b'\x89PNG\r\n\x1a\n') or data[12:16] != b'IHDR':
                raise ValueError('The chart output is not a PNG image.')
            return data

    def render_document(self, registration, *, context):
        if registration.get('type') not in DOCUMENT_TYPES:
            raise ValueError('The document renderer only accepts fixed text or table forms.')
        payload = canonical_json_bytes({'operation': 'render', 'registration': registration})
        if len(payload) > 1024 * 1024:
            raise ValueError('Document input exceeds the fixed 1 MiB limit.')
        Draft202012Validator(render_input_schema()).validate({'registration': registration})
        runtime = self.program_root / 'runtime' / 'data-chart'
        helper = runtime / 'yichen-data-chart-renderer.exe'
        if not helper.is_file() or not (runtime / 'node' / 'node.exe').is_file():
            raise ValueError('The bundled fixed document renderer is unavailable.')
        context.raise_if_cancelled()
        self.root.mkdir(parents=True, exist_ok=True)
        if self.root.is_symlink() or getattr(self.root, 'is_junction', lambda: False)():
            raise ValueError('Document temporary root must be host-owned.')
        with tempfile.TemporaryDirectory(prefix='render-', dir=self.root) as directory:
            work = Path(directory)
            temporary = work / 'temporary'
            temporary.mkdir()
            env = {key: value for key, value in os.environ.items()
                   if key.upper() in {'SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE', 'COMSPEC'}}
            env.update(TEMP=str(temporary), TMP=str(temporary),
                       CHART_TOOLKIT_DATA_ROOT=str(work), CHART_TOOLKIT_RENDERER=str(helper),
                       CHART_TOOLKIT_PROGRAM_ROOT=str(self.program_root), ARCHIFY_UPDATE_CHECK_DISABLED='1')
            result = self.runner.run([str(helper), '--tool-host'], cwd=work,
                timeout_seconds=min(_TIMEOUT, context.remaining_timeout_ms()) / 1000,
                output_limit_bytes=128 * 1024, cancellation_check=context.is_cancelled,
                environment=env, environment_mode='replace', input_bytes=payload)
            if result.exit_code != 0:
                raise _document_failure(result.stderr)
            output = json.loads(result.stdout)
            images = output.get('images') if isinstance(output, dict) else None
            if (not isinstance(output, dict) or output.get('status') != 'completed'
                    or not isinstance(images, list) or not 1 <= len(images) <= 2):
                raise ValueError('The fixed renderer returned an invalid document receipt.')
            pages = []
            for index, item in enumerate(images):
                chart_id = registration['id'] + ('-p2' if index else '')
                relative = item.get('png') if isinstance(item, dict) else None
                if (not isinstance(item, dict) or item.get('id') != chart_id
                        or item.get('document_id') != registration['id']
                        or item.get('page') != index + 1 or item.get('page_count') != len(images)
                        or not isinstance(relative, str) or re.fullmatch(
                            r'outputs/render-[0-9a-f-]+/' + re.escape(chart_id) + r'\.png', relative) is None):
                    raise ValueError('The document pages escaped their fixed producer scope or order.')
                target = work
                for segment in relative.split('/'):
                    target = target / segment
                    if target.is_symlink() or getattr(target, 'is_junction', lambda: False)():
                        raise ValueError('Document output links are not allowed.')
                if not target.is_file() or target.stat().st_nlink != 1 or not 32 <= target.stat().st_size <= _MAX_DOCUMENT_PNG:
                    raise ValueError('The document image is missing or exceeds the attachment limit.')
                data = target.read_bytes()
                if not data.startswith(b'\x89PNG\r\n\x1a\n') or data[12:16] != b'IHDR':
                    raise ValueError('The document output is not a PNG image.')
                width, height = int.from_bytes(data[16:20], 'big'), int.from_bytes(data[20:24], 'big')
                if not (0 < width <= 16384 and 0 < height <= 16384 and width * height <= 64 * 1024 * 1024):
                    raise ValueError('The document image exceeds the final pixel budget.')
                pages.append(data)
            if sum(map(len, pages)) > _MAX_DOCUMENT_PNG:
                raise _DocumentRenderFailure('document/bytes')
            return tuple(pages)


def create_data_chart_descriptor(*, checked_at_unix_ms):
    return UnifiedToolDescriptor.create(
        descriptor_ref=DATA_CHART_DESCRIPTOR_REF, descriptor_version=1,
        display_name='Data Chart',
        description=('Create task-local PNG charts only when requested or necessary. '
                     'First read_guide (with chart_type when known) for guidance and form; '
                     'then render registration. Ordinary questions need neither. '
                     'Reuse unchanged guidance within this task.'),
        origin=ToolOriginDescriptor.create(source_kind=ToolSourceKind.COMMON,
            origin_ref='workbench.data-chart.v1', origin_authority_ref=_MANAGEMENT,
            execution_authority_ref=DATA_CHART_AUTHORITY_REF,
            package_id=None, package_version=None, package_digest=None,
            package_handler_ref=None, package_host_operation=None,
            mcp_server_ref=None, mcp_configuration_sha256=None,
            skill_ref=None, delegated_descriptor_ref=None, managed_asset_refs=()),
        input_schema={'type': 'object', 'properties': {
            'action': {'enum': ['read_guide', 'render']},
            'chart_type': {'type': 'string'}, 'registration': {'type': 'object'}},
            'required': ['action'], 'additionalProperties': False,
            'allOf': [
                {'if': {'properties': {'action': {'const': 'render'}}},
                 'then': {'required': ['registration'], 'not': {'required': ['chart_type']}}},
                {'if': {'properties': {'action': {'const': 'read_guide'}}},
                 'then': {'not': {'required': ['registration']}}}]},
        output_schema={'type': 'object', 'additionalProperties': True},
        security=ToolSecurityDescriptor.create(
            authorization_policy_ref='workbench.tool.current-task.v1',
            permission_authority_ref=_MANAGEMENT, permission_refs=(_PERMISSION,),
            sandbox_policy_ref='workbench.data-chart.fixed-renderer.v1',
            network_policy_ref='workbench.network.offline.v1',
            credential_authority_ref=None, secret_material_visible_to_model=False),
        effect_class=ToolEffectClass.WORKBENCH_STATE,
        idempotency_semantics=ToolIdempotencySemantics.NON_REPLAYABLE,
        concurrency_class_ref='workbench.data-chart.local', cost_class_ref='workbench.data-chart.local',
        rate_scope_ref='task-execution', retry_policy_ref='workbench.data-chart.no-replay.v1',
        timeout_ms=_TIMEOUT, cancellation_semantics=ToolCancellationSemantics.COOPERATIVE,
        output_projector_ref='workbench:v2:deterministic-envelope', output_projector_revision=1,
        required_capability_refs=(_PERMISSION,), provided_capability_refs=('workbench.data-chart.png.v1',),
        progressive_disclosure_tags=('chart', 'task-local'),
        health=ToolHealthSnapshot.create(state=ToolAvailabilityState.AVAILABLE,
            health_revision=1, checked_at_unix_ms=max(1, checked_at_unix_ms), reason_code=None))


class DataChartToolBackend:
    descriptor_ref = DATA_CHART_DESCRIPTOR_REF

    def __init__(self, *, descriptor, renderer):
        self._descriptor, self._renderer = descriptor, renderer

    def query(self, request, *, context):
        context.assert_request(request)
        return None

    def reconcile(self, request, *, context):
        context.assert_request(request)
        return None

    def execute(self, request, *, context):
        context.assert_request(request)
        context.raise_if_cancelled()
        started = time.monotonic()
        arguments = json.loads(canonical_json_bytes(request.arguments))
        self._descriptor.validate_arguments(arguments)
        commits = ()
        image = None
        document_pages = None
        error = None
        try:
            if arguments['action'] == 'read_guide':
                payload = _read_tool_guide(arguments.get('chart_type'))
            else:
                registration = arguments['registration']
                if registration.get('type') in DOCUMENT_TYPES:
                    document_pages = self._renderer.render_document(registration, context=context)
                    if (not isinstance(document_pages, tuple) or not 1 <= len(document_pages) <= 2
                            or any(not isinstance(page, bytes) for page in document_pages)
                            or sum(map(len, document_pages)) > _MAX_DOCUMENT_PNG):
                        document_pages = None
                        raise ValueError('The fixed document renderer returned an invalid image batch.')
                    payload = {'status': 'completed', 'id': registration['id'], 'media_type': 'image/png',
                               'document_id': registration['id'], 'page_count': len(document_pages)}
                else:
                    image = self._renderer.render(registration, context=context)
                    payload = {'status': 'completed', 'id': registration['id'], 'media_type': 'image/png'}
        except (ValueError, OSError, ValidationError, ControlledProcessError) as failure:
            cancelled = isinstance(failure, ControlledProcessError) and failure.code == 'process_cancelled'
            error = ErrorEnvelope(code='workbench.data-chart.cancelled' if cancelled else 'workbench.data-chart.failed',
                message='Chart operation was cancelled.' if cancelled else
                    'Chart operation failed. Check the selected form and bundled renderer availability.',
                retryable=False)
            payload = {'status': 'failed', 'repair': 'Read the selected chart guide; do not blindly replay an interrupted render.'}
            if arguments.get('registration', {}).get('type') in DOCUMENT_TYPES:
                payload.update(text_preserved=True, fallback='original_text')
                if isinstance(failure, _DocumentRenderFailure):
                    payload.update(renderer_code=failure.code, diagnostics=list(failure.diagnostics))
        if image is not None or document_pages is not None:
            pages = (image,) if image is not None else document_pages
            attachments = tuple(GenericPackageBinaryAttachment(
                attachment_ref='chart:' + registration['id'] + (':page:' + str(index + 1) if document_pages is not None else ''),
                media_type='image/png', sha256=hashlib.sha256(page).hexdigest(), data=page)
                for index, page in enumerate(pages))
            if document_pages is not None:
                payload['pages'] = [{'attachment_ref': attachment.attachment_ref, 'page': index + 1,
                                     'page_count': len(pages), 'document_id': registration['id']}
                                    for index, attachment in enumerate(attachments)]
            # Common tools have no package identity. The existing Task ingress
            # checks those exact None origin fields and the current attempt.
            commits = context.execution_control().commit_canonical_attachment_batch(
                package_id=None, package_version=None, package_digest=None, handler_ref=None,
                attempt_ref=request.attempt_ref, idempotency_key=request.idempotency_key,
                attachments=attachments, canonical_result_max_bytes=_MAX_RESULT,
                business_result_size_bytes=len(canonical_json_bytes(payload)), outcome_known=True,
                cumulative_usage=MeasuredBudgetVector.known_zero())
            payload['artifacts'] = [item.artifact.model_dump(mode='json') for item in commits]
        return self._outcome(request, payload=payload, error=error, started=started,
                             commits=commits, artifact_bytes=len(image) if image is not None else
                             0 if document_pages is None else sum(map(len, document_pages)))

    def _outcome(self, request, *, payload, error, started, commits, artifact_bytes):
        now = time.time_ns() // 1_000_000
        elapsed = max(0, int((time.monotonic() - started) * 1000))
        digest = canonical_sha256([request.request_sha256, payload, now])
        receipt = 'data-chart-receipt:' + digest
        provenance = create_with_digests(MeasurementProvenance, digest_fields=('provenance_sha256',),
            authority_ref=DATA_CHART_AUTHORITY_REF, source_kind=MeasurementSourceKind.TOOL_RECEIPT,
            source_receipt_ref=receipt, source_receipt_sha256=digest, attempt_ref=request.attempt_ref,
            generation=request.generation, method_ref='workbench.data-chart.fixed-renderer.v1',
            measured_at_unix_ms=now, cumulative=True)
        return ToolBackendOutcome.create(attempt_ref=request.attempt_ref,
            result_ref='data-chart-result:' + digest,
            state=(ToolAttemptState.SUCCEEDED if error is None else
                   ToolAttemptState.CANCELLED if error.code == 'workbench.data-chart.cancelled' else ToolAttemptState.FAILED),
            disposition=ToolExecutionDisposition.EXECUTED_NO_EFFECT,
            executed=True, effect=False, effect_ref=None, outcome_known=True, retryable=False,
            retry_after_unix_ms=None, receipt_ref=receipt, responsibility_receipt_ref=None,
            measurement_responsibility_receipt_ref=None, payload=payload, media_type='application/json',
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=MeasuredBudgetVector.known_zero(wall_time_ms=elapsed,
                active_time_ms=elapsed, tool_cost_units=1, artifact_bytes=artifact_bytes,
                step_working_set_bytes=artifact_bytes + len(canonical_json_bytes(payload))),
            measurement_provenance=(provenance,), error=error, completed_at_unix_ms=now,
            canonical_artifact_commits=commits)


@dataclass(frozen=True, slots=True)
class DataChartBackendIdentityAuthority:
    descriptor: UnifiedToolDescriptor
    backend: DataChartToolBackend
    authority_ref = DATA_CHART_AUTHORITY_REF

    def verify_backend_identity(self, *, descriptor, backend):
        return type(backend) is DataChartToolBackend and backend is self.backend and descriptor == self.descriptor


def create_data_chart_tool_bundle(*, checked_at_unix_ms, program_root, data_root, renderer=None):
    from ..production_config import ManagedNonWebToolBundle
    descriptor = create_data_chart_descriptor(checked_at_unix_ms=checked_at_unix_ms)
    backend = DataChartToolBackend(descriptor=descriptor,
        renderer=renderer or FixedChartRenderer(program_root=program_root, data_root=data_root))
    reserved = tool_result_reservation_bytes(canonical_max_bytes=_MAX_RESULT,
                                            policy=default_tool_output_projection_policy())
    reserved['artifact_bytes'] += _MAX_DOCUMENT_PNG
    profile = ToolAttemptReservationProfile.create(profile_ref='workbench.data-chart.profile.v1',
        descriptor_ref=descriptor.descriptor_ref, descriptor_sha256=descriptor.descriptor_sha256,
        cost_class_ref=descriptor.cost_class_ref, rate_scope_ref=descriptor.rate_scope_ref,
        retry_policy_ref=descriptor.retry_policy_ref, timeout_ms=descriptor.timeout_ms,
        reservation=BudgetLimitVector.from_overrides(wall_time_ms=_TIMEOUT, active_time_ms=_TIMEOUT,
            tool_cost_units=1, step_working_set_bytes=_MAX_DOCUMENT_PNG + _MAX_RESULT, **reserved))
    authority = DataChartBackendIdentityAuthority(descriptor, backend)
    return ManagedNonWebToolBundle(descriptors=(descriptor,), attempt_reservation_profiles=(profile,),
        backends={descriptor.descriptor_ref: backend}, backend_identity_authorities={authority.authority_ref: authority})
