"""Turn-local decoder counts. Never persist tool names, model keys or values."""

from collections import Counter

from jsonschema import Draft202012Validator

from ..tools.descriptors import _tool_json_ready


_PREFIX = "workbench.common.conversation-engineering."
_FIELDS = frozenset("""
    title output_path format blocks kind level runs text style label rows header_rows
    column_weights items marker indent rowspan colspan review_items location source
    sources path page box attachment_id tool_refs note action command
""".split())


def _group(ref):
    if ref.startswith("tool-package:"):
        from core.conversation_framework.engineering_tools import NOTE_ENGINEERING_OPERATIONS
        if NOTE_ENGINEERING_OPERATIONS.get(ref) == "read_page":
            return "notes_page"
    if ref == "workbench.common.window-note-update.v1":
        return "window_note"
    if ref == _PREFIX + "notes-export.v1":
        return "notes_export"
    if ref.startswith(_PREFIX + "notes-"):
        return "notes_other"
    return "engineering" if ref.startswith(_PREFIX) else "other"


def schema_issue(descriptor, arguments):
    # Only on an already rejected call. A oneOf failure on a block normally
    # points at the entire block, not the required field inside its own branch.
    try:
        schema = _tool_json_ready(descriptor.input_schema)
        error = next(Draft202012Validator(schema).iter_errors(arguments))
        for _ in range(6):
            if error.validator != "oneOf" or not isinstance(error.instance, dict):
                break
            kind = error.instance.get("kind")
            if not isinstance(kind, str):
                break
            branches = error.validator_value
            index = next((i for i, branch in enumerate(branches)
                          if branch.get("properties", {}).get("kind", {}).get("const") == kind), None)
            nested = next((child for child in error.context if child.schema_path[0] == index), None)
            if nested is None:
                break
            error = nested
        field = next((part for part in reversed(error.absolute_path) if part in _FIELDS), "root")
        if error.validator == "required" and isinstance(error.instance, dict):
            missing = next((key for key in error.validator_value if key not in error.instance), None)
            field = missing if missing in _FIELDS else "other"
        rule = error.validator
        if rule == "type" and error.validator_value in ("array", "object", "string", "integer", "boolean"):
            rule = error.validator_value
        elif rule not in ("required", "additionalProperties", "oneOf", "enum", "const", "type"):
            rule = "constraint"
        return field, rule
    except Exception:
        # Diagnostics cannot change the existing rejection or its repair budget.
        return "other", "schema"


class ArgumentChecks:
    def __init__(self):
        self.counts = {}
        self.issues = Counter()
        self._rejected = None

    def observe(self, ref, *, step, issue=None):
        group = _group(ref)
        same = self._rejected == (ref, step - 1)
        self._rejected = (ref, step) if issue else None
        # First valid, first invalid, same-tool repair valid, same-tool repair invalid.
        counts = self.counts.setdefault(group, [0, 0, 0, 0])
        counts[2 * int(same) + int(issue is not None)] += 1
        if issue:
            self.issues[(group, *issue)] += 1

    def summary(self):
        if not self.counts:
            return {}
        return {"argument_checks": {
            "counts": {key: list(values) for key, values in self.counts.items()},
            "issues": [[*key, n] for key, n in self.issues.most_common(6)],
        }}
