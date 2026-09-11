"""Adapt OpenAI results and provider errors at the shared ACR boundary."""

from __future__ import annotations

import json
import re
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any


class OpenAIAgentError(RuntimeError):
    """An SDK/provider failure that should fail the current stage."""

    def __init__(
        self,
        message: str,
        *,
        retryable: bool = True,
        code: str | None = None,
    ) -> None:
        super().__init__(message)
        self.retryable = retryable
        self.code = code


@dataclass(frozen=True)
class ProviderErrorInfo:
    status_code: int | None = None
    code: str | None = None
    error_type: str | None = None
    param: str | None = None
    request_id: str | None = None

    @classmethod
    def from_payload(
        cls, payload: Any, *, status_code: int | None = None, request_id: object = None,
    ) -> ProviderErrorInfo:
        """Use only structured identifiers, never raw messages or request bodies."""
        if not isinstance(payload, Mapping):
            payload = {}
        nested = payload.get("error") or payload.get("detail")
        if isinstance(nested, Mapping):
            payload = {**payload, **nested}

        def identifier(value: object) -> str | None:
            if isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", value):
                return value
            return None

        return cls(
            status_code=status_code,
            code=identifier(payload.get("code")) or identifier(payload.get("error")),
            error_type=identifier(payload.get("type")),
            param=identifier(payload.get("param")),
            request_id=identifier(request_id),
        )


def extract_http_error_info(error: Exception) -> ProviderErrorInfo:
    """Find the SDK status error even when the runner wrapped it."""
    current: BaseException | None = error
    seen: set[int] = set()
    while current is not None and id(current) not in seen:
        seen.add(id(current))
        status = getattr(current, "status_code", None)
        body = getattr(current, "body", None)
        if status is not None or body is not None:
            return ProviderErrorInfo.from_payload(
                body, status_code=status, request_id=getattr(current, "request_id", None),
            )
        current = current.__cause__ or current.__context__
    return ProviderErrorInfo()


def _http_error_type(error: Exception) -> str | None:
    return extract_http_error_info(error).error_type


def _dump(value: Any) -> str:
    if hasattr(value, "model_dump_json"):
        return value.model_dump_json()
    try:
        return json.dumps(value, ensure_ascii=False, default=str)
    except TypeError:
        return str(value)


def _usage(result: Any) -> dict[str, Any]:
    usage = getattr(result, "context_wrapper", None)
    usage = getattr(usage, "usage", None) or getattr(result, "usage", None)
    if usage is None:
        return {"reported": False}
    if hasattr(usage, "model_dump"):
        value = usage.model_dump()
    elif hasattr(usage, "__dict__"):
        value = dict(usage.__dict__)
    else:
        value = {"value": str(usage)}
    details = value.get("input_tokens_details")
    if hasattr(details, "model_dump"):
        details = details.model_dump()
    if not isinstance(details, Mapping):
        details = {}
    value.update(
        input=value.get("input_tokens"),
        output=value.get("output_tokens"),
        total=value.get("total_tokens"),
        cache_read=details.get("cached_tokens"),
        cache_write=details.get("cache_write_tokens"),
        turns=value.get("requests"),
        tool_calls=sum(
            getattr(item, "type", None) == "tool_call_item"
            for item in getattr(result, "new_items", ()) or ()
        ),
        reported=True,
    )
    # SDK versions have returned nested RequestUsage objects from model_dump;
    # event logs are JSONL and must never fail after a successful API call.
    try:
        return json.loads(json.dumps(value, ensure_ascii=False, default=str))
    except (TypeError, ValueError):
        return {"value": str(value)}


def _reasoning_summary(result: Any) -> str | None:
    for item in getattr(result, "new_items", ()) or ():
        raw = getattr(item, "raw_item", None)
        summary = getattr(raw, "summary", None)
        if summary:
            return str(summary)
    return None
