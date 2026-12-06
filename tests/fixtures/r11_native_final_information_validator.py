"""Pure schema check for actual native-test FSI JSON; no PG, provider or model."""
from __future__ import annotations

import json
from pathlib import Path
import sys

from pydantic import ValidationError

from core.beichen_hub.information_control.contracts import FinalStandardInformation


def validate(value: object) -> None:
    try:
        FinalStandardInformation.model_validate(value)
    except ValidationError as error:
        safe = [{"loc": list(item["loc"]), "type": item["type"]}
                for item in error.errors(include_input=False, include_url=False)]
        raise SystemExit(json.dumps(safe, ensure_ascii=True)) from None


def compound_case(sequence: int, text: str) -> dict[str, object]:
    value = json.loads(Path(__file__).with_name("r11_compound_formal_information_v1.json").read_text(encoding="utf-8"))
    information_id = f"r11-encrypted-compound-{sequence}"
    value["information_id"] = information_id
    value["idempotency_key"] = information_id
    value["final_hash"] = f"{sequence:064x}"
    value["experience_order"] = sequence
    value["content"][0]["text"] = text
    value["source_proof"]["external_message_id"] = information_id
    value["raw_evidence"]["reference"] = f"r11-compound-evidence-{sequence}"
    return value


if __name__ == "__main__":
    if sys.argv[1:] == ["--compound-self-check"]:
        validate(compound_case(1, "\u4e2d\u6587 actual encrypted T0 compound body " * 12_000))
        validate(compound_case(2, "Healthy T1 only after sealing T0 must survive repair"))
        print('{"validated_compound_cases":2,"postgres":false,"model":false}')
    elif not sys.argv[1:]:
        validate(json.loads(sys.stdin.buffer.read().decode("utf-8")))
        print('{"validated":true}')
    else:
        raise SystemExit("unsupported fixture validator mode")
