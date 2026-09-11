"""ChatGPT plan adapter helpers: client isolation, tool namespace, and error policy."""

from __future__ import annotations

import os
from collections.abc import Awaitable, Callable, Mapping
from typing import Any

from ...config import RunConfig
from ..protocol import AbortRunError
from .protocol import OpenAIAgentError, ProviderErrorInfo, extract_http_error_info


CHATGPT_API_BASE_URL = "https://api.openai.com/v1"
CHATGPT_USAGE_URL = "https://chatgpt.com/settings/usage"
CHATGPT_TOOL_NAMESPACE = "acr"
CHATGPT_TOOL_NAMESPACE_DESCRIPTION = (
    "Read-only Aster Code Review repository, git, and coding guideline tools."
)
QUOTA_EXCEEDED_ERROR_CODE = "subscription_sharing_usage_limit_exceeded"
_NON_RETRYABLE_ERROR_CODES = {
    QUOTA_EXCEEDED_ERROR_CODE,
    "model_not_found",
    "invalid_request_error",
    "invalid_prompt",
}


def validate_chatgpt_environment() -> None:
    """Reject process environment variables that could override ChatGPT auth headers."""

    if os.environ.get("OPENAI_CUSTOM_HEADERS", "").strip():
        raise AbortRunError(
            "OPENAI_CUSTOM_HEADERS must be unset when openai.adapter = 'chatgpt' "
            "to prevent overriding OAuth authentication headers.",
            code="UNSAFE_CUSTOM_HEADERS",
        )
    for name in ("OPENAI_AGENTS_DONT_LOG_MODEL_DATA", "OPENAI_AGENTS_DONT_LOG_TOOL_DATA"):
        if name in os.environ and os.environ[name].strip().lower() not in {"1", "true"}:
            raise AbortRunError(f"{name} must remain enabled for ChatGPT login.", code="UNSAFE_SDK_LOGGING")


def build_chatgpt_client(
    token_provider: Callable[[], Awaitable[str]],
    *,
    http_client: Any = None,
) -> Any:
    """Construct an isolated AsyncOpenAI client bound to official Responses API."""

    validate_chatgpt_environment()
    from openai import AsyncOpenAI, DefaultAsyncHttpxClient, omit

    transport_client = http_client if http_client is not None else DefaultAsyncHttpxClient(follow_redirects=False)
    return AsyncOpenAI(
        api_key=token_provider,
        base_url=CHATGPT_API_BASE_URL,
        default_headers={
            "OpenAI-Organization": omit,
            "OpenAI-Project": omit,
            "OpenAI-Admin-Key": omit,
        },
        http_client=transport_client,
        max_retries=0,
    )


def wrap_chatgpt_tools(tools: list[Any]) -> list[Any]:
    """Place non-empty ACR function tools into the fixed `acr` namespace."""

    if not tools:
        return []
    from agents import tool_namespace

    return tool_namespace(name=CHATGPT_TOOL_NAMESPACE, description=CHATGPT_TOOL_NAMESPACE_DESCRIPTION, tools=tools)


def chatgpt_model_settings_kwargs(base: Mapping[str, Any]) -> dict[str, Any]:
    """Apply ChatGPT preview Responses settings without unsupported parameters."""

    return {
        **base,
        "store": False,
        "response_include": ["reasoning.encrypted_content"],
    }


def format_billing_notice(config: RunConfig) -> str:
    """Describe the active adapter and billing source without revealing secrets."""

    adapter = config.provider.adapter
    if config.provider.adapter_source == "env":
        via = " via ACR_OPENAI_ADAPTER"
    elif config.provider.adapter_source == "override":
        via = " via CLI override"
    else:
        via = ""
    if adapter == "chatgpt":
        return (
            f"[acr] Using ChatGPT plan (adapter=chatgpt{via}) · "
            f"Manage usage {CHATGPT_USAGE_URL}"
        )
    if adapter == "openai":
        return f"[acr] Using OpenAI API key (adapter=openai{via})"
    if adapter == "any-llm":
        return f"[acr] Using API key relay (adapter=any-llm{via})"
    return f"[acr] Using adapter={adapter}{via}"


def extract_stream_failure(event: Any) -> ProviderErrorInfo | None:
    """Preserve the error code before the SDK turns a failed response into text."""
    if event.type != "raw_response_event":
        return None
    data = event.data
    if data.type == "response.failed":
        error = data.response.error
    elif data.type == "error":
        error = data
    else:
        return None
    if hasattr(error, "model_dump"):
        error = error.model_dump()
    return ProviderErrorInfo.from_payload(error)


def is_non_retryable_chatgpt_error(error: Exception) -> bool:
    if isinstance(error, AbortRunError):
        return True
    info = extract_http_error_info(error)
    return info.code in _NON_RETRYABLE_ERROR_CODES or info.status_code in {400, 401, 403, 404}


def classify_chatgpt_error(
    error: Exception,
    *,
    stage: str,
    persona: str | None,
    model: str,
    stream_error: ProviderErrorInfo | None,
) -> OpenAIAgentError | AbortRunError:
    """Use known fields only. Provider messages may contain credentials or inputs."""
    info = stream_error or extract_http_error_info(error)
    location = f"{stage} ({persona})" if persona else stage
    if info.request_id:
        location += f" (request_id: {info.request_id})"
    if info.code == QUOTA_EXCEEDED_ERROR_CODE:
        return AbortRunError(
            f"ACR reached its ChatGPT plan usage limit during {location}. "
            f"Run aborted. Check usage and app limits at {CHATGPT_USAGE_URL}",
            code=info.code,
        )
    if info.status_code == 401:
        return AbortRunError(
            f"ChatGPT rejected the login during {location}. Check your account or run tools/acr/run.sh auth login.",
            code="HTTP_401",
        )

    status = f" (HTTP {info.status_code})" if info.status_code else ""
    if info.code == "model_not_found" or info.param == "model" or info.status_code == 404:
        setting = "agent.persona_review.model" if stage == "persona" else "agent.postprocess.model"
        detail = f"Model {model!r} may be unavailable. Check {setting} and account permissions."
    elif info.status_code == 403:
        detail = "Check your account, workspace and plan eligibility."
    elif info.status_code == 429:
        detail = "Rate limited. Try again later."
    elif info.param:
        detail = f"Check the request parameter {info.param!r}."
    else:
        detail = info.code or type(error).__name__
    return OpenAIAgentError(
        f"ChatGPT request failed during {location}{status}. {detail}",
        retryable=(
            info.code not in _NON_RETRYABLE_ERROR_CODES
            and info.status_code in {None, 408, 409, 429, 500, 502, 503, 504}
        ),
        code=info.code,
    )
