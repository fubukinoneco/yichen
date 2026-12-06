from __future__ import annotations

import json
from pathlib import Path
import re
import sys

try:
    from .check_release_schema_matrix import _group_end
except ImportError:
    from check_release_schema_matrix import _group_end


ROOT = Path(__file__).resolve().parents[2]
POLICY_PATH = ROOT / "architecture/core_module_boundary_policy.json"
SOURCE_SUFFIXES = {".rs", ".ts", ".tsx"}


def main() -> int:
    policy = json.loads(POLICY_PATH.read_text(encoding="utf-8"))
    failures: list[str] = []
    if policy.get("schema_version") != 1:
        failures.append("core module boundary policy must use schema_version 1")

    for rule in policy.get("production_source_rules", []):
        relative = rule.get("path")
        patterns = rule.get("forbidden_patterns")
        if not isinstance(relative, str) or not isinstance(patterns, list):
            failures.append(f"invalid core boundary rule: {rule!r}")
            continue
        source_paths = source_paths_for(relative)
        if not source_paths:
            failures.append(f"core boundary path has no source files: {relative}")
            continue
        for path in source_paths:
            source = production_source(path)
            for pattern in patterns:
                match = re.search(pattern, source, flags=re.MULTILINE)
                if match:
                    line = source.count("\n", 0, match.start()) + 1
                    failures.append(
                        f"{path.relative_to(ROOT).as_posix()}:{line} violates forbidden pattern {pattern!r}"
                    )

    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print("Core module boundary policy passed.")
    return 0


def source_paths_for(relative: str) -> list[Path]:
    target = ROOT / relative
    if target.is_file():
        return [target]
    if not target.is_dir():
        return []
    return sorted(path for path in target.rglob("*") if path.suffix in SOURCE_SUFFIXES)


def production_source(path: Path) -> str:
    source = path.read_text(encoding="utf-8")
    if path.suffix == ".rs":
        return without_rust_test_items(source)
    return source


def _requires_test(expression: list[str]) -> bool:
    if expression == ["test"]:
        return True
    if len(expression) < 3 or expression[0] not in {"all", "any"}:
        return False
    if expression[1] != "(" or _group_end(expression, 1) != len(expression) - 1:
        return False
    arguments: list[list[str]] = []
    start = index = 2
    while index < len(expression) - 1:
        if expression[index] in {"(", "[", "{"}:
            index = _group_end(expression, index) + 1
        elif expression[index] == ",":
            arguments.append(expression[start:index])
            start = index = index + 1
        else:
            index += 1
    if start < index:
        arguments.append(expression[start:index])
    required = [_requires_test(argument) for argument in arguments]
    return any(required) if expression[0] == "all" else bool(required) and all(required)


def _rust_token_spans(source: str) -> list[tuple[str, int, int]]:
    pattern = re.compile(
        r'\s+|//[^\n]*|/\*|(?:b|c)?r(#{0,255})"|(?:b|c)?"(?:\\.|[^"\\])*"|'
        r"'(?:\\(?:u\{[^}]*\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'|"
        r"[A-Za-z_][A-Za-z_0-9]*|[0-9]+|::|[^\s]",
        re.DOTALL,
    )
    tokens: list[tuple[str, int, int]] = []
    position = 0
    while position < len(source):
        match = pattern.match(source, position)
        assert match is not None
        token, end = match.group(), match.end()
        if token == "/*":
            depth = 1
            while depth:
                marker = re.search(r"/\*|\*/", source[end:])
                if marker is None:
                    raise ValueError("unterminated Rust comment")
                depth += 1 if marker.group() == "/*" else -1
                end += marker.end()
        elif match.group(1) is not None:
            terminator = '"' + match.group(1)
            closing = source.find(terminator, end)
            if closing == -1:
                raise ValueError("unterminated Rust raw string")
            end = closing + len(terminator)
            tokens.append((source[position:end], position, end))
        elif not token.isspace() and not token.startswith("//"):
            if token == '"':
                raise ValueError("unterminated Rust string")
            tokens.append((token, position, end))
        position = end
    return tokens


def without_rust_test_items(source: str) -> str:
    spans = _rust_token_spans(source)
    tokens = [token for token, _, _ in spans]
    result = list(source)
    index = 0
    while index < len(tokens):
        if tokens[index:index + 2] != ["#", "["]:
            index += 1
            continue
        start = index
        test_only = False
        while tokens[index:index + 2] == ["#", "["]:
            close = _group_end(tokens, index + 1)
            attribute = tokens[index + 2:close]
            if attribute[:2] == ["cfg", "("] and attribute[-1:] == [")"]:
                test_only |= _requires_test(attribute[2:-1])
            index = close + 1
        if not test_only:
            continue
        # Only remove the attributed item, not its containing impl/module or
        # subsequent production items. Keep offsets for accurate diagnostics.
        cursor = index
        header: list[str] = []
        angles = 0
        end = None
        while cursor < len(tokens):
            token = tokens[cursor]
            if token in {"(", "[", "{"}:
                close = _group_end(tokens, cursor)
                if token == "{" and "!" in header:
                    end = close + 1
                    break
                if token == "{" and any(word in header for word in
                        {"fn", "mod", "struct", "enum", "impl", "trait", "union", "extern"}) and not any(
                        word in header for word in {"use", "static", "type"}) and not (
                        "const" in header and "fn" not in header):
                    end = close + 1
                    break
                if token == "{" and angles == 0 and not any(
                        word in header for word in {"use", "static", "const", "type", "let", "="}):
                    # An unfamiliar braced form must not consume the next item.
                    break
                cursor = close + 1
                continue
            if token == ";" or (token == "," and angles == 0):
                end = cursor + 1
                break
            if token == "}":
                end = cursor
                break
            if token == "<":
                angles += 1
            elif token == ">":
                angles = max(0, angles - 1)
            header.append(token)
            cursor += 1
        if end is None or end <= index:
            # Unknown syntax must not hide production code.
            continue
        left, right = spans[start][1], spans[end - 1][2]
        result[left:right] = ["\n" if char == "\n" else " " for char in source[left:right]]
        index = end
    return "".join(result)


if __name__ == "__main__":
    raise SystemExit(main())
