"""Browser Automation ability protocol.

Scripts for browser control, navigation, interaction, and data extraction.

This protocol is auto-registered via PROTOCOL.md in this folder.
"""

# Import shared state from shared module
from .shared import (
    clear_browser_state,
    get_browser_instances,
    get_page_instances,
    set_browser_instances,
    set_page_instances,
)

__all__ = [
    "clear_browser_state",
    "get_browser_instances",
    "get_page_instances",
    "set_browser_instances",
    "set_page_instances",
]
