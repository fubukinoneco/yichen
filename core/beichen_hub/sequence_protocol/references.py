from __future__ import annotations

from ..contracts import (
    AbilityProtocol,
    ProtocolInterfaceCatalogSnapshot,
    ProtocolInterfaceRef,
    ProtocolReferenceCheckResult,
    ProtocolReferenceIssue,
)


class NodeReferenceChecker:
    def check_protocol(
        self,
        protocol: AbilityProtocol,
        catalog: ProtocolInterfaceCatalogSnapshot,
    ) -> ProtocolReferenceCheckResult:
        return _check_refs(
            refs=[
                (node.node_id, node.interface_ref)
                for node in protocol.nodes
            ],
            catalog=catalog,
        )


def _check_refs(
    *,
    refs: list[tuple[str, ProtocolInterfaceRef | None]],
    catalog: ProtocolInterfaceCatalogSnapshot,
) -> ProtocolReferenceCheckResult:
    issues: list[ProtocolReferenceIssue] = []
    for node_id, ref in refs:
        if ref is None:
            continue
        if catalog.contains(ref):
            continue
        issues.append(
            ProtocolReferenceIssue(
                issue_code="missing_interface_ref",
                message="The node references an interface material that is not registered.",
                node_id=node_id,
                kind=ref.kind,
                ref_id=ref.ref_id,
            )
        )
    if not issues:
        return ProtocolReferenceCheckResult.ok()
    return ProtocolReferenceCheckResult(valid=False, issues=issues)
