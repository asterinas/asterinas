"""Collect bounded, shared verification evidence from the original review target."""

from __future__ import annotations

import json
import os
import re
import subprocess
from pathlib import Path, PurePosixPath
from typing import Mapping, Sequence

from .contracts import ReviewComment
from .disclosure import DisclosureError, query_exact
from .resolve import ResolvedTarget


MAX_LOCATIONS = 24
MAX_BLOB_BYTES = 1_048_576
MAX_SOURCE_BYTES = 8192
MAX_SOURCE_LINES = 160
MAX_FILE_LINES = 80
MAX_RULE_BYTES = 16_384
MAX_INDEXED_SITES = 4096
MAX_RELATED_SITES = 3
MAX_SYMBOL_SITES = 8
CONTEXT_LINES = 6
Location = tuple[str, int]
_SYMBOL = re.compile(r"\b(?:fn|struct|enum|trait)\s+(\w+)|\b([A-Za-z_]\w*)\s*\(")
_RULES = re.compile(r"^GUIDELINE_CHUNKS persona=(\w+) ids=([a-z0-9,-]+) digest=([a-f0-9]{64}) ")


def is_source_path(value: str) -> bool:
    path = PurePosixPath(value)
    return (
        0 < len(value) <= 512 and value.isprintable() and bool(path.parts)
        and not path.is_absolute() and str(path) == value
        and not {".git", ".."}.intersection(path.parts)
    )


class EvidenceIndex:
    """Track locations, not code or model prose, for one successful reviewer attempt."""

    def __init__(self) -> None:
        self.rules: set[tuple[str, str, str]] = set()
        self._sites: dict[str, dict[Location, bool]] = {}
        self._size = 0

    def record(self, tool: str | None, output: object) -> None:
        if tool == "guideline.show" and isinstance(output, str):
            if header := _RULES.match(output):
                self.rules.update((header[1], header[3], name) for name in header[2].split(","))
        elif tool == "source.read" and isinstance(output, list):
            for page in output:
                if not isinstance(page, dict) or not isinstance(page.get("content"), str):
                    continue
                request = page.get("request")
                if not isinstance(request, dict) or not isinstance(request.get("path"), str):
                    continue
                path = request["path"]
                for line in page["content"].splitlines():
                    if match := re.match(r"^([1-9]\d{0,9}): (.*)", line):
                        self._record_line(path, int(match[1]), match[2])
        elif tool == "source.search" and isinstance(output, str):
            hits = output.partition("\n\nDefinition context (")[0]
            for line in hits.splitlines():
                if match := re.match(r"^([^:]+):([1-9]\d{0,9}):(.*)", line):
                    self._record_line(match[1], int(match[2]), match[3])

    def _record_line(self, path: str, number: int, text: str) -> None:
        if self._size >= MAX_INDEXED_SITES or not is_source_path(path):
            return
        for match in _SYMBOL.finditer(text[:512].partition("//")[0]):
            name = match[1] or match[2]
            if len(name) < 2:
                continue
            sites = self._sites.setdefault(name, {})
            if len(sites) > MAX_SYMBOL_SITES:
                continue
            location = (path, number)
            if location not in sites:
                sites[location] = bool(match[1])
                self._size += 1
                if self._size >= MAX_INDEXED_SITES:
                    break

    def related(self, comment: ReviewComment) -> list[Location]:
        if not comment.line:
            return []
        names = re.findall(r"`(?:\w+(?:::|\.))*(\w+)(?:\([^`]*\))?`", comment.problem)
        names.extend(match[1] for match in _SYMBOL.finditer(comment.diff or "") if match[1])
        selected = [(comment.file, comment.line)]
        for name in dict.fromkeys(names):
            sites = self._sites.get(name, {})
            if len(sites) > MAX_SYMBOL_SITES or sum(sites.values()) > 1:
                continue
            for path, number in sorted(sites, key=sites.get, reverse=True):
                if any(path == file and abs(number - line) <= CONTEXT_LINES for file, line in selected):
                    continue
                selected.append((path, number))
                if len(selected) > MAX_RELATED_SITES:
                    return selected[1:]
        return selected[1:]


def cited_rules(root: Path, names: Mapping[str, set[str]], digests: Mapping[str, str]) -> list[str]:
    """Re-fetch only previously seen, cited rules under the original catalog digest."""
    chunks = []
    remaining = MAX_RULE_BYTES
    for persona, short_names in names.items():
        try:
            chunk = query_exact(root, persona, digests[persona], sorted(short_names))
        except (DisclosureError, OSError):
            continue
        size = len(chunk.encode())
        if size <= remaining:
            chunks.append(chunk)
            remaining -= size
    return chunks


def _committed_lines(target: ResolvedTarget, wanted: dict[str, set[int]]) -> dict[str, dict[int, str]]:
    head = target.meta.get("head", "")
    if not re.fullmatch(r"[0-9a-f]{4,64}", head):
        return {}

    def git(*args: str) -> bytes:
        return subprocess.check_output(
            ["git", "--literal-pathspecs", *args], cwd=target.repo_root,
            stderr=subprocess.DEVNULL, timeout=5,
        )

    sources = {}
    try:
        entries = git("ls-tree", "-lz", head, "--", *wanted)
    except (OSError, subprocess.SubprocessError):
        return {}
    for entry in entries.split(b"\0"):
        if not entry:
            continue
        metadata, raw_path = entry.split(b"\t", 1)
        mode, kind, oid, size = metadata.split()
        name = os.fsdecode(raw_path)
        if name not in wanted or mode not in (b"100644", b"100755") or kind != b"blob" or int(size) > MAX_BLOB_BYTES:
            continue
        try:
            content = git("cat-file", "blob", oid.decode()).decode("utf-8")
        except (OSError, subprocess.SubprocessError, UnicodeError):
            continue
        if "\0" not in content:
            sources[name] = {
                number: text for number, text in enumerate(content.splitlines(), 1)
                if number in wanted[name]
            }
    return sources


def _input_lines(target: ResolvedTarget, wanted: dict[str, set[int]]) -> dict[str, dict[int, str]]:
    sources: dict[str, dict[int, str]] = {}
    name = ""
    for line in target.canonical_input.split("\n"):
        if header := re.fullmatch(r"===== (.+?)(?: lines \d+-\d+)? =====", line):
            name = header[1]
        elif name in wanted and (row := re.fullmatch(r" *(\d+)\t(.*)", line)):
            number = int(row[1])
            if number in wanted[name]:
                sources.setdefault(name, {})[number] = row[2]
    return sources


def _window(line: int) -> range:
    return range(max(1, line - CONTEXT_LINES), line + CONTEXT_LINES + 1)


def verification_sources(
    target: ResolvedTarget, comments: Sequence[ReviewComment], related: Sequence[Location] = (),
) -> dict[str, str]:
    """Prioritize primary locations, then merge overlapping windows by file and line."""
    locations = [(comment.file, comment.line) for comment in comments if comment.line]
    locations.extend(related)
    sites = list(dict.fromkeys(site for site in locations if is_source_path(site[0])))[:MAX_LOCATIONS]
    if not sites:
        return {}
    wanted: dict[str, set[int]] = {}
    for name, line in sites:
        wanted.setdefault(name, set()).update(_window(line))
    load = _committed_lines if target.mode == "diff" else _input_lines
    sources = load(target, wanted)
    selected: dict[str, set[int]] = {}
    result: dict[str, str] = {}
    remaining = MAX_SOURCE_LINES
    for name, line in sites:
        lines = sources.get(name, {})
        if line not in lines:
            continue
        previous = selected.get(name, set())
        numbers = previous.union(lines.keys() & _window(line))
        added = len(numbers) - len(previous)
        if not added or added > remaining or len(numbers) > MAX_FILE_LINES:
            continue
        excerpt = "\n".join(f"{number}: {lines[number]}" for number in sorted(numbers))
        updated = {**result, name: excerpt}
        if len(json.dumps(updated, ensure_ascii=False).encode()) <= MAX_SOURCE_BYTES:
            result = updated
            selected[name] = numbers
            remaining -= added
    return result
