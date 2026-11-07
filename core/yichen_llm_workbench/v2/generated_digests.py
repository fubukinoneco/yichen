from __future__ import annotations

from dataclasses import dataclass
from typing import Any, TypeVar

from pydantic import BaseModel, ValidationInfo


_Contract = TypeVar("_Contract", bound=BaseModel)


@dataclass(frozen=True, slots=True)
class _DigestCreation:
    target: BaseModel
    fields: frozenset[str]


def create_with_digests(
    contract: type[_Contract], *, digest_fields: tuple[str, ...], **values: Any,
) -> _Contract:
    """Validate a new fact and calculate its digests once, after field validation."""
    target = contract.__new__(contract)
    return contract.__pydantic_validator__.validate_python(
        {**values, **dict.fromkeys(digest_fields, "0" * 64)},
        self_instance=target,
        context=_DigestCreation(target, frozenset(digest_fields)),
    )


def set_or_check_digest(
    target: BaseModel,
    info: ValidationInfo,
    field: str,
    calculated: str,
    error: str,
) -> None:
    context = info.context
    if (
        isinstance(context, _DigestCreation)
        and context.target is target
        and field in context.fields
    ):
        object.__setattr__(target, field, calculated)
    elif getattr(target, field) != calculated:
        raise ValueError(error)
