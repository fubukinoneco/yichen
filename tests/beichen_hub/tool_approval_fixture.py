from core.beichen_hub.capabilities.approval_review import ToolApprovalReviews


class PreReviewedApprovals(ToolApprovalReviews):
    """Lower-layer confirmation fixtures start after the separately tested review stage."""

    def claim(self, request, definition, context):
        existing = super().claim(request, definition, context)
        if existing:
            return existing
        pending = self.require(request, definition, context)
        self.record({"review_reference":pending["review_reference"],
            "necessity":"Exercise the original confirmation contract.",
            "planned_operations":"Execute only the exact frozen fixture target.",
            "risks_and_boundaries":"Isolated fixture; retain all original policy and grant checks.",
            "self_review":"The review stage is a precondition of this lower-layer fixture."}, context)
        return super().claim(request, definition, context)
