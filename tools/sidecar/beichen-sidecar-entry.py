from __future__ import annotations

import sys

VISION_CONTROL_UTILITY_SWITCH = "--vision-control-utility"
MANAGED_SCRIPT_UTILITY_SWITCH = "--managed-script-worker"
MANAGED_MCP_UTILITY_SWITCH = "--managed-mcp-worker"
MAINTENANCE_INSPECT_SWITCH = "--maintenance-inspect"
CONVERSATION_IMAGE_CODEC_SWITCH = "--conversation-image-codec"


def main() -> int:
    if len(sys.argv) > 1 and sys.argv[1] == CONVERSATION_IMAGE_CODEC_SWITCH:
        from core.conversation_image_codec_cli import main as image_codec_main

        return image_codec_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == MAINTENANCE_INSPECT_SWITCH:
        from core.beichen_hub.maintenance_inspect import main as maintenance_main

        return maintenance_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == MANAGED_SCRIPT_UTILITY_SWITCH:
        from core.beichen_hub.sequence_protocol.managed_script_worker import (
            main as managed_script_main,
        )

        return managed_script_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == MANAGED_MCP_UTILITY_SWITCH:
        from core.beichen_hub.sequence_protocol.managed_mcp_server_worker import (
            main as managed_mcp_main,
        )

        return managed_mcp_main(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == VISION_CONTROL_UTILITY_SWITCH:
        from core.beichen_hub.tools.vision_control.utility_cli import (
            main as vision_control_main,
        )

        return vision_control_main(sys.argv[2:])
    from core.beichen_hub.sidecar import main as sidecar_main

    return sidecar_main()


if __name__ == "__main__":
    raise SystemExit(main())
