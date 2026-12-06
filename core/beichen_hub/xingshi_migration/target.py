from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from typing import Any, Callable, Mapping, Sequence

from ..experience_journal.contracts import ExperienceAppendRequest, ExperienceReadItem, ExperienceProvenance, ExperienceIntegrityState, ExperienceObjectReference
from ..experience_journal.migration import (
    MIGRATION_PRODUCER, MAX_MIGRATION_PAGE_BYTES, MAX_MIGRATION_PAGE_ENTRIES,
    MAX_MIGRATION_SINGLETON_BYTES, MigrationJournalSource,
)
from ..experience_journal.normalization import ExperienceEnvelopeCodec
from ..experience_journal.normalization import ExperienceNormalizerRegistry
from ..information_control.contracts import (
    AudienceVisibility, ChannelActor, ChannelNormalizedInformation, ChannelPath,
    CompletenessStatus, FinalStandardInformation, GovernanceProjection, IdentityProjection,
    InformationActorKind, InformationAudience, InformationCategory, InformationCompleteness,
    InformationDirection, InformationExtension, InformationTarget, IngressDomain,
    ProjectionEvidence, ProjectionStatus, RawEvidence, RawEvidenceStatus, RuntimeCorrelation,
    SourceProof, TargetKind, TextInformationPart, ExtensionVisibility, build_final_internal,
    canonical_json_hash,
)
from ..information_control.service import InformationControlService


@dataclass(frozen=True, slots=True)
class PreparedMigrationHistory:
    sources: tuple[MigrationJournalSource, ...]
    completion: ExperienceAppendRequest
    completion_final: FinalStandardInformation
    imported_history_sha256: str
    completion_journal_content_hash: str


def plan_migration_append_pages(prepared: PreparedMigrationHistory, *, compression_threshold_bytes: int,
                                maximum_logical_bytes: int,
                                check_scope: Callable[[], None] | None = None) -> list[list[int]]:
    codec = ExperienceEnvelopeCodec(compression_threshold_bytes)
    logical_limit = min(maximum_logical_bytes, MAX_MIGRATION_SINGLETON_BYTES)
    completion_bytes = codec.encode(prepared.completion.envelope).uncompressed_bytes
    if completion_bytes > min(logical_limit, MAX_MIGRATION_PAGE_BYTES):
        raise ValueError("completion exceeds native page budget")
    pages: list[list[int]] = []
    start, size = 0, 0
    for index, source in enumerate(prepared.sources):
        if check_scope is not None and index % 64 == 0:
            check_scope()
        item_size = codec.encode(source.request.envelope).uncompressed_bytes
        if item_size > logical_limit:
            raise ValueError("source exceeds target logical payload budget")
        if item_size > MAX_MIGRATION_PAGE_BYTES:
            if start < index:
                pages.append([start, index])
            pages.append([index, index + 1])
            start, size = index + 1, 0
            continue
        if index - start >= MAX_MIGRATION_PAGE_ENTRIES or size + item_size > MAX_MIGRATION_PAGE_BYTES:
            pages.append([start, index])
            start, size = index, 0
        size += item_size
    count = len(prepared.sources)
    if start < count:
        pages.append([start, count])
    # Completion has its own small, once-only owner transaction even when
    # the last source nearly fills the logical or ordinary-page budget.
    pages.append([count, count])
    return pages


def _journal_hash(request: ExperienceAppendRequest) -> str:
    return ExperienceNormalizerRegistry().normalize(version="canonical-json-v1", algorithm="sha256",
        producer_id=request.producer_id, envelope=request.envelope).content_hash


def _request(final: FinalStandardInformation, *, operation: str, key: str, imported: bool) -> ExperienceAppendRequest:
    request = InformationControlService._append_request(final)
    value = request.model_dump(mode="python")
    value.update(producer_id=MIGRATION_PRODUCER, idempotency_key=f"{operation}:{key}")
    if imported:
        source = next(extension.value for extension in final.extensions if extension.namespace == "beichen.xingshi.migration")
        value["envelope"].update(provenance=ExperienceProvenance.IMPORTED,
            integrity_state=ExperienceIntegrityState.LEGACY_IMPORTED,
            import_reference=ExperienceObjectReference(owner_module=MIGRATION_PRODUCER, reference_kind="package_source",
                reference_id=f"{source['package_id']}:{source['source_entry_id']}", version_id=source["source_final_hash"]))
    return ExperienceAppendRequest.model_validate(value)


def prepare_migration_history(*, operation_id: str, package_id: str, workspace_id: str,
                              source_items: Sequence[ExperienceReadItem], prepared_at: datetime,
                              attachment_references: Mapping[str, str] | None = None,
                              check_scope: Callable[[], None] | None = None) -> PreparedMigrationHistory:
    """Compatible adapter only. Package admission does not call this schema gate."""
    if len(source_items) > 100_000 or len(operation_id) != 64 or len(package_id) != 64:
        raise ValueError("migration history exceeds the native candidate budget")
    attachments = attachment_references or {}
    originals: dict[str, FinalStandardInformation] = {}
    items: dict[str, ExperienceReadItem] = {}
    ordered = []
    previous_sequence = 0
    for index, item in enumerate(source_items):
        if check_scope is not None and index % 64 == 0:
            check_scope()
        if item.envelope is None or item.sequence <= previous_sequence:
            raise ValueError("migration source is not an ordered healthy M01 history")
        previous_sequence = item.sequence
        final = FinalStandardInformation.model_validate(item.envelope.content.inline_snapshot)
        if final.final_hash != canonical_json_hash(final.model_dump(mode="python", exclude={"final_hash"})):
            raise ValueError("migration source final-information hash is invalid")
        if final.information_id in originals:
            raise ValueError("migration source has duplicate final-information identities")
        originals[final.information_id] = final
        items[final.information_id] = item
        ordered.append(final.information_id)
    target_ids = {key: "migration:" + canonical_json_hash({"operation_id": operation_id,
        "package_id": package_id, "source_entry_id": items[key].entry_id})[:40] for key in ordered}
    prepared: dict[str, FinalStandardInformation] = {}
    visiting: set[str] = set()

    def remap(key: str) -> FinalStandardInformation:
        if key in prepared:
            return prepared[key]
        if key in visiting:
            raise ValueError("cyclic versioned source references require a custom adapter")
        visiting.add(key)
        original = originals[key]
        value = original.model_dump(mode="python", exclude={"final_hash"})
        value["information_id"] = target_ids[key]
        value["idempotency_key"] = f"{operation_id}:information:{items[key].sequence}"
        # Old runtime correlations are historical evidence, never new target runs.
        value["runtime"] = RuntimeCorrelation().model_dump(mode="python")
        for relation in value["relations"]:
            source_id = relation["reference_id"]
            if source_id in target_ids:
                relation["reference_id"] = target_ids[source_id]
                if relation["reference_revision"] is not None:
                    if relation["reference_revision"] != originals[source_id].final_hash:
                        raise ValueError("source reference revision does not match the imported history")
                    relation["reference_revision"] = remap(source_id).final_hash
        for evidence in (*value["source_proof"]["evidence"], *value["identity"]["evidence"], *value["governance"]["evidence"]):
            source_id = evidence["evidence_id"]
            if source_id in target_ids:
                evidence["evidence_id"] = target_ids[source_id]
                for field in ("revision", "sha256"):
                    if evidence.get(field) == originals[source_id].final_hash:
                        evidence[field] = remap(source_id).final_hash
        for part in value["content"]:
            if part["kind"] == "reference" and part["reference_id"] in target_ids:
                part["reference_id"] = target_ids[part["reference_id"]]
            if part["kind"] == "attachment":
                if part["durable_reference"] not in attachments:
                    raise ValueError("attachment requires a real target owner receipt before direct import")
                part["durable_reference"] = attachments[part["durable_reference"]]
        raw = value["raw_evidence"]
        if raw.get("reference") is not None:
            if raw["reference"] not in attachments:
                raise ValueError("raw evidence requires a real target owner receipt before direct import")
            raw["reference"] = attachments[raw["reference"]]
        extensions = [extension for extension in value["extensions"] if extension["namespace"] != "beichen.xingshi.migration"]
        prior_migration = [extension for extension in value["extensions"] if extension["namespace"] == "beichen.xingshi.migration"]
        extensions.append(InformationExtension(namespace="beichen.xingshi.migration", type_name="source",
            version="1", visibility=ExtensionVisibility.FACT_ONLY, value={
                "operation_id": operation_id, "package_id": package_id,
                "source_entry_id": items[key].entry_id, "source_sequence": items[key].sequence,
                "source_information_id": key, "source_final_hash": original.final_hash,
                "source_runtime": original.runtime.model_dump(mode="json"),
                "prior_migration": prior_migration,
            }).model_dump(mode="python"))
        value["extensions"] = extensions
        final = FinalStandardInformation.model_validate({**value, "final_hash": canonical_json_hash(value)})
        prepared[key] = final
        visiting.remove(key)
        return final

    sources = []
    for ordinal, key in enumerate(ordered):
        if check_scope is not None and ordinal % 64 == 0:
            check_scope()
        final = remap(key)
        request = _request(final, operation=operation_id, key=f"source:{ordinal}", imported=True)
        item = items[key]
        binding = {"source_ordinal": ordinal, "source_entry_id": item.entry_id,
            "source_origin_m01_seq": item.sequence, "source_journal_content_hash": item.content_hash,
            "source_information_id": key, "source_final_hash": originals[key].final_hash,
            "target_information_id": final.information_id, "target_final_hash": final.final_hash,
            "target_journal_content_hash": _journal_hash(request)}
        sources.append(MigrationJournalSource(binding, request))
    information_id = "migration-completion:" + operation_id[:40]
    evidence = (ProjectionEvidence(provider=MIGRATION_PRODUCER, evidence_id=operation_id, revision="native-migration-v2"),)
    channel = ChannelNormalizedInformation(information_id=information_id, idempotency_key=f"{operation_id}:completion",
        category=InformationCategory.SYSTEM_NOTIFICATION, direction=InformationDirection.INTERNAL,
        path=ChannelPath(ingress_domain=IngressDomain.SYSTEM_INTERNAL, stable_endpoint="module:xingshi_graph", activity_scope=workspace_id),
        actor=ChannelActor(kind=InformationActorKind.SYSTEM_COMPONENT, channel_account_id=MIGRATION_PRODUCER,
            display_name_snapshot="Stargraph", channel_role="native_migration_coordinator"),
        target=InformationTarget(kind=TargetKind.SYSTEM, target_id=workspace_id),
        audience=InformationAudience(visibility=AudienceVisibility.INTERNAL),
        content=(TextInformationPart(part_id=f"{information_id}:0", text="Stargraph migration completed. Imported memory is now continued on this device."),),
        source_proof=SourceProof(connector_id=MIGRATION_PRODUCER, adapter="desktop.native_migration_coordinator",
            protocol="native-migration-v2", external_message_id=operation_id, normalization_version="native-migration-v2"),
        raw_evidence=RawEvidence(status=RawEvidenceStatus.UNAVAILABLE),
        completeness=InformationCompleteness(status=CompletenessStatus.COMPLETE))
    final = build_final_internal(channel, observed_at=prepared_at, experience_order=1, standardized_at=prepared_at,
        identity=IdentityProjection(status=ProjectionStatus.RESOLVED, revision="native-migration-v2", evidence=evidence,
            canonical_subject_id="system:beichen.xingshi.migration", canonical_display_name="Stargraph"),
        governance=GovernanceProjection(status=ProjectionStatus.RESOLVED, revision="native-migration-v2", evidence=evidence,
            administrative_identity=False, allowed_scopes=("migration.completion.observe",), denied_scopes=("system.admin",)),
        runtime=RuntimeCorrelation(), source_revision=canonical_json_hash({"operation_id": operation_id, "package_id": package_id}))
    completion = _request(final, operation=operation_id, key="completion", imported=False)
    return PreparedMigrationHistory(tuple(sources), completion, final,
        canonical_json_hash([source.source_binding for source in sources]), _journal_hash(completion))
