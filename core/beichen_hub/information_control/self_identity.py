from __future__ import annotations

from ..governance.contracts import STRANGER_GROUP_ID
from .contracts import IdentityProjection, ProjectionStatus


BEICHEN_SELF_PERSON_ID = "PID_00000000000000000000000000"


def is_beichen_self_identity(identity: IdentityProjection) -> bool:
    """Only an exact, host-resolved relationship record can mark a self sender."""
    profile = identity.person_profile
    return (
        identity.status == ProjectionStatus.RESOLVED
        and identity.canonical_subject_id == BEICHEN_SELF_PERSON_ID
        and identity.permission_group_id == STRANGER_GROUP_ID
        and profile is not None
        and profile.record_id == BEICHEN_SELF_PERSON_ID
        and profile.person_id == BEICHEN_SELF_PERSON_ID
    )
