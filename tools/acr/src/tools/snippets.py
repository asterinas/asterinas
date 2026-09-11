"""Bounded source excerpts for repository tools and verification."""

from __future__ import annotations

import re


MAX_DEFINITION_LINES = 96
MAX_DEFINITION_BYTES = 4096

_ITEM = re.compile(
    r"^(?P<indent>[ \t]*)(?:pub(?:\([^)]*\))?\s+)?"
    r"(?:(?:async|const|unsafe|extern(?:\s+\"[^\"]*\")?)\s+)*"
    r"(?P<kind>fn|struct|enum|trait|union|macro_rules!)\s+(?P<name>(?:r#)?\w+)"
)
_IMPL = re.compile(r"^impl(?:<[^<>{}]*>)?\s+(?P<name>\w+)(?:<[^<>{}]*>)?\s*\{")
_LITERALS = re.compile(r"""//.*|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])'""")


def numbered(lines: list[str], start: int, end: int) -> str:
    return "\n".join(f"{number}: {lines[number - 1]}" for number in range(start, end + 1))


def matches_definition(line: str, query: str) -> bool:
    item = _ITEM.match(line)
    if not item:
        return False
    start = line.find(query)
    return 0 <= start <= item.start("name") and start + len(query) >= item.end("name")


def _item_end(lines: list[str], start: int, limit: int, indent: str) -> int | None:
    """Return the exclusive end of a short rustfmt-style item, or decline ambiguous boundaries."""
    depth = 0
    for index in range(start, limit):
        line = lines[index]
        if len(line) > MAX_DEFINITION_BYTES or re.search(r'\b(?:b|c)?r#*"', line):
            return None
        code = _LITERALS.sub("", line).rstrip()
        if "/*" in code or '"' in code:
            return None
        if not code:
            continue
        if not depth and index > start and _ITEM.match(code):
            return None
        if not depth and "{" not in code and code.endswith(";"):
            return index + 1 if "struct " in lines[start] else None
        for offset, char in enumerate(code):
            if char == "{":
                depth += 1
            elif char == "}":
                depth -= 1
                if depth < 0:
                    return None
                if depth:
                    continue
                if offset != len(code) - 1 or (index > start and code != indent + "}"):
                    return None
                return index + 1
    return None


def definition_excerpt(lines: list[str], number: int) -> str | None:
    index = number - 1
    item = _ITEM.match(lines[index])
    if not item:
        return None
    indent = item["indent"]
    start = index
    while start > max(0, index - 8) and lines[start - 1].startswith((indent + "///", indent + "#[")):
        start -= 1
    limit = min(len(lines), start + MAX_DEFINITION_LINES)
    end = _item_end(lines, index, limit, indent)
    if end is None:
        return None
    if item["kind"] in ("struct", "enum", "union"):
        following = end
        while following < min(end + 4, len(lines)) and not lines[following].strip():
            following += 1
        if following < len(lines) and lines[following].startswith(indent):
            impl = _IMPL.match(lines[following][len(indent):])
            if impl and impl["name"] == item["name"]:
                end = _item_end(lines, following, limit, indent)
                if end is None:
                    return None
    if end - start <= 1:
        return None
    return numbered(lines, start + 1, end)
