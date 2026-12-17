from __future__ import annotations

from typing import Annotated

from pydantic import Field, StringConstraints


InteractionOptions = Annotated[
    list[Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=240)]],
    Field(max_length=3),
]
InteractionDecisionFeedback = Annotated[
    str, StringConstraints(strip_whitespace=True, min_length=1, max_length=1024)
]
InteractionReplyText = Annotated[str, StringConstraints(min_length=1, max_length=8192)]
