from __future__ import annotations

from ..contracts import (
    AssetRef,
    ConnectorManifest,
    ConnectorSource,
    ConnectorTrustLevel,
    ConnectorType,
    InformationType,
    MemoryPolicy,
    PayloadPart,
    PayloadPartType,
    ReplyPolicy,
    RoutingPolicy,
    StandardActor,
    StandardActorKind,
    StandardInformation,
    StandardTarget,
    StandardTargetKind,
    ToolHint,
)
from .bridge import ConnectorRuntimeBridge


CAMERA_CONNECTOR_ID = "camera.local.main"


class LocalCameraConnector:
    connector_id = CAMERA_CONNECTOR_ID

    def __init__(
        self,
        *,
        bridge: ConnectorRuntimeBridge | None = None,
        runtime_instance_id: str = "camera-default",
    ) -> None:
        self.bridge = bridge or ConnectorRuntimeBridge()
        self.runtime_instance_id = runtime_instance_id

    def manifest(self) -> ConnectorManifest:
        return ConnectorManifest(
            connector_id=self.connector_id,
            connector_name="Local camera visual observation connector",
            connector_type=ConnectorType.VISUAL_SENSOR,
            connector_version="0.1.0",
            supported_platform="local_camera",
            supported_modalities=[PayloadPartType.CAMERA_FRAME],
            trust_level=ConnectorTrustLevel.LOCAL,
            default_reply_policy=ReplyPolicy.NO_REPLY,
            default_memory_policy=MemoryPolicy.CONDITIONAL_WRITE,
            frontend_fields={
                "configurable": [
                    "enabled",
                    "sample_interval_seconds",
                    "max_submit_per_minute",
                    "change_threshold",
                ]
            },
        )

    def frame_observation(
        self,
        *,
        asset: AssetRef,
        session_id: str = "camera-local-environment",
        device_id: str = "local-camera",
        alt_text: str | None = None,
    ) -> StandardInformation:
        return StandardInformation(
            information_type=InformationType.OBSERVATION,
            connector_id=self.connector_id,
            source=ConnectorSource(
                platform="local_camera",
                device_id=device_id,
                metadata={"instance_id": self.runtime_instance_id},
            ),
            actor=StandardActor(
                kind=StandardActorKind.SENSOR,
                external_id=device_id,
                display_name="Local Camera",
            ),
            target=StandardTarget(
                kind=StandardTargetKind.ENVIRONMENT,
                target_id="environment",
                address={"scope": "system", "device_id": device_id},
            ),
            payload_parts=[
                PayloadPart(
                    part_type=PayloadPartType.CAMERA_FRAME,
                    asset_ref=asset,
                    mime_type=asset.mime_type,
                    size_bytes=asset.size_bytes,
                    alt_text=alt_text,
                )
            ],
            reply_policy=ReplyPolicy.NO_REPLY,
            memory_policy=MemoryPolicy.CONDITIONAL_WRITE,
            routing_policy=RoutingPolicy(
                session_id=session_id,
                control_mode="project",
                work_mode_id=1,
            ),
            tool_hint=ToolHint.VISUAL_UNDERSTANDING_POSSIBLE,
            tags=["camera", "visual_observation", "environment"],
            metadata={
                "runtime_adapter": self.connector_id,
                "runtime_instance_id": self.runtime_instance_id,
            },
        )
