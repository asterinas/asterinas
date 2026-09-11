"""OpenAI Agents SDK adapter.

SDK-specific integration stays in this package. The rest of ACR consumes the
provider-neutral protocol from :mod:`acr.agents.protocol`.
"""

from __future__ import annotations

import asyncio
import hashlib
import os
import sys
import time
import uuid
from typing import Any

from ...config import RunConfig
from ...tools.protocol import ToolBroker
from ..protocol import AbortRunError, AgentEvent, AgentRequest, AgentResponse, CancellationToken
from .chatgpt import (
    QUOTA_EXCEEDED_ERROR_CODE,
    build_chatgpt_client,
    chatgpt_model_settings_kwargs,
    classify_chatgpt_error,
    extract_stream_failure,
    format_billing_notice,
    is_non_retryable_chatgpt_error,
    validate_chatgpt_environment,
    wrap_chatgpt_tools,
)
from .protocol import OpenAIAgentError, _dump, _http_error_type, _reasoning_summary, _usage
from .tools import function_tools


class OpenAIAgentsBackend:
    def __init__(
        self,
        config: RunConfig,
        *,
        broker: ToolBroker | None = None,
        chatgpt_session: Any | None = None,
    ):
        self.config = config.validate()
        self.broker = broker
        self._billing_notice_emitted = False
        self._chatgpt_session: Any | None = None
        if self.config.provider.adapter == "chatgpt":
            validate_chatgpt_environment()
            from .chatgpt_auth import ChatGPTSession

            self._chatgpt_session = chatgpt_session or ChatGPTSession()
            self._chatgpt_session.check_ready()
        elif not self.config.provider.api_key:
            hint = " (OPENAI_API_KEY is no longer read)" if "OPENAI_API_KEY" in os.environ else ""
            raise OpenAIAgentError(f"{self.config.provider.api_key_env} is not set{hint}")

    def _emit_billing_notice_once(self) -> None:
        if not self._billing_notice_emitted:
            self._billing_notice_emitted = True
            print(format_billing_notice(self.config), file=sys.stderr, flush=True)

    async def run(self, request: AgentRequest, *, event_sink=None, cancellation: CancellationToken | None = None) -> AgentResponse:
        token = cancellation or CancellationToken()
        token.raise_if_cancelled()
        self._emit_billing_notice_once()
        agent_run_id = str(uuid.uuid4())
        started = time.monotonic()
        self._event(event_sink, AgentEvent("started", agent_run_id, request.role, request.persona, input_sha256=_sha(request.review_input.content), status="running"))
        try:
            sdk_task = asyncio.create_task(
                self._run_sdk(
                    request,
                    event_sink=event_sink,
                    agent_run_id=agent_run_id,
                )
            )
            cancel_task = asyncio.create_task(token.wait())
            try:
                done, _pending = await asyncio.wait(
                    {sdk_task, cancel_task},
                    timeout=request.timeout_seconds,
                    return_when=asyncio.FIRST_COMPLETED,
                )
                if not done:
                    raise asyncio.TimeoutError
                token.raise_if_cancelled()
                result = sdk_task.result()
            finally:
                # Drain both tasks even if a sibling aborts just as this SDK call fails.
                cancel_task.cancel()
                sdk_task.cancel()
                await asyncio.gather(sdk_task, cancel_task, return_exceptions=True)
            final_output = result.final_output
            raw = final_output if isinstance(final_output, str) else _dump(final_output)
            usage = _usage(result)
            response = AgentResponse(
                value=final_output,
                agent_run_id=agent_run_id,
                usage=usage,
                raw_output=raw,
                reasoning_summary=_reasoning_summary(result),
            )
            self._event(event_sink, AgentEvent("completed", agent_run_id, request.role, request.persona, output_sha256=_sha(raw), usage=usage, status="completed", data={"duration_ms": int((time.monotonic() - started) * 1000), "reasoning": response.reasoning_summary or "unavailable", "model": request.model or self.config.model_for(request.role)}))
            return response
        except asyncio.TimeoutError as exc:
            self._event(event_sink, AgentEvent("error", agent_run_id, request.role, request.persona, status="timeout", data={"duration_ms": int((time.monotonic() - started) * 1000)}))
            raise OpenAIAgentError("AGENT_TIMEOUT") from exc
        except asyncio.CancelledError:
            self._event(event_sink, AgentEvent("cancelled", agent_run_id, request.role, request.persona, status="cancelled"))
            raise
        except (AbortRunError, OpenAIAgentError) as exc:
            status = "aborted" if isinstance(exc, AbortRunError) else "error"
            self._event(event_sink, AgentEvent(
                "error", agent_run_id, request.role, request.persona, status=status,
                data={"error_type": type(exc).__name__, "error_code": exc.code, "error": str(exc)[:500]},
            ))
            raise
        except Exception as exc:
            safe_error = type(exc).__name__ if self._chatgpt_session else str(exc)
            self._event(event_sink, AgentEvent("error", agent_run_id, request.role, request.persona, status="error", data={"error_type": type(exc).__name__, "error": safe_error[:500]}))
            raise OpenAIAgentError(f"agent request failed: {safe_error}") from exc

    async def _run_sdk(
        self,
        request: AgentRequest,
        *,
        event_sink=None,
        agent_run_id: str = "",
    ):
        try:
            from agents import Agent, AgentOutputSchema, ModelSettings, Runner, RunConfig as SDKRunConfig, custom_span
        except ImportError as exc:  # pragma: no cover - exercised in dependency-free installs
            raise OpenAIAgentError("openai-agents SDK is not installed") from exc
        from .tracing import local_trace_active

        is_chatgpt = self.config.provider.adapter == "chatgpt"
        model_name = request.model or self.config.model_for(request.role)
        model, resource = self._build_model(model_name)
        reasoning_effort = self._reasoning_effort_for(request.role)
        settings_kwargs: dict[str, Any] = {
            "reasoning": {"effort": reasoning_effort},
            "include_usage": True,
            "retry": self._build_retry_settings(),
        }
        if is_chatgpt:
            settings_kwargs = chatgpt_model_settings_kwargs(settings_kwargs)
        settings = ModelSettings(**settings_kwargs)
        allowed = set(request.invocation.tool_policy.allow) if request.invocation is not None else {spec.name for spec in request.tools}
        tools: list[Any] = []
        if self.broker is not None:
            def tool_sink(event: dict[str, Any]) -> None:
                self._event(
                    event_sink,
                    AgentEvent(
                        event.get("event", "tool.event"),
                        agent_run_id,
                        request.role,
                        request.persona,
                        tool_name=event.get("tool"),
                        status=("completed" if event.get("event") == "tool.completed" else "error" if event.get("event") == "tool.failed" else "running"),
                        data={key: value for key, value in event.items() if key not in {"event", "tool"}},
                    ),
                )
            scoped = self.broker.policy(allowed, event_hook=tool_sink)
            tools = function_tools(scoped)
            if is_chatgpt and tools:
                tools = wrap_chatgpt_tools(tools)
        output_type = request.output_schema
        # OpenAI strict schemas cannot represent arbitrary string-key maps.
        # Consolidation still receives a typed Pydantic result and is parsed
        # fail-closed by the stage; only the provider-side schema strictness is
        # relaxed for this map-shaped contract.
        if request.role == "consolidation" and output_type is not None:
            output_type = AgentOutputSchema(output_type, strict_json_schema=False)
        agent = Agent(
            name=request.role,
            instructions=request.stable_instructions.text,
            model=model,
            model_settings=settings,
            output_type=output_type,
            tools=tools,
        )
        trace_data: dict[str, Any] = {
            "acr_stage": request.role,
            "acr_persona": request.persona,
            "acr_agent_run_id": agent_run_id,
            "acr_model": model_name,
            "acr_input_sha256": _sha(request.review_input.content),
            "acr_instructions_sha256": _sha(request.stable_instructions.text),
        }
        if not is_chatgpt:
            trace_data["input"] = request.review_input.content
            trace_data["instructions"] = request.stable_instructions.text
        sdk_run_config = SDKRunConfig(
            tracing_disabled=not (self.config.tracing_enabled and local_trace_active()),
            # EventLogger redacts recognized credentials in local traces; ChatGPT
            # plan mode also disables sensitive trace content export.
            trace_include_sensitive_data=not is_chatgpt,
            workflow_name=f"ACR {request.role}",
            trace_metadata={
                "acr_stage": request.role,
                "acr_persona": request.persona or "",
                "acr_agent_run_id": agent_run_id,
            },
        )
        stream_result: Any = None
        last_stream_error = None
        try:
            # The custom span is the stable correlation point for ACR metadata;
            # SDK agent/generation/function spans are nested beneath it.
            with custom_span(
                f"acr.agent.{request.role}",
                data=trace_data,
                disabled=not (self.config.tracing_enabled and local_trace_active()),
            ):
                if self.config.stream:
                    stream_result = Runner.run_streamed(
                        agent,
                        request.review_input.content,
                        max_turns=None,
                        run_config=sdk_run_config,
                    )
                    async for event in stream_result.stream_events():
                        if not is_chatgpt:
                            continue
                        failure = extract_stream_failure(event)
                        if failure is not None:
                            last_stream_error = failure
                            if failure.code == QUOTA_EXCEEDED_ERROR_CODE:
                                stream_result.cancel()
                                raise OpenAIAgentError("ChatGPT plan limit reached")
                    return stream_result
                return await Runner.run(
                    agent,
                    request.review_input.content,
                    # Omitting this argument enables the SDK's default turn cap.
                    max_turns=None,
                    run_config=sdk_run_config,
                )
        except asyncio.CancelledError:
            if stream_result is not None:
                stream_result.cancel()
            raise
        except AbortRunError:
            raise
        except Exception as exc:
            if not is_chatgpt:
                raise
            raise classify_chatgpt_error(
                exc, stage=request.role, persona=request.persona, model=model_name, stream_error=last_stream_error,
            ) from None
        finally:
            await resource.close()

    def _build_model(self, model_name: str) -> tuple[Any, Any]:
        """Build the TOML-selected SDK model and its closeable resource."""

        adapter = self.config.provider.adapter
        if adapter in {"openai", "chatgpt"}:
            from openai import AsyncOpenAI
            from agents.models.openai_chatcompletions import OpenAIChatCompletionsModel
            from agents.models.openai_responses import OpenAIResponsesModel

            if self._chatgpt_session:
                client = build_chatgpt_client(self._chatgpt_session.access_token)
            else:
                client_kwargs: dict[str, Any] = {"api_key": self.config.provider.api_key}
                if self.config.provider.base_url:
                    client_kwargs["base_url"] = self.config.provider.base_url
                client = AsyncOpenAI(**client_kwargs)
            if self.config.wire_api == "responses":
                return OpenAIResponsesModel(model_name, openai_client=client), client
            return OpenAIChatCompletionsModel(model_name, openai_client=client), client

        if adapter == "any-llm":
            try:
                from agents.extensions.models.any_llm_model import AnyLLMModel
            except ImportError as exc:
                raise OpenAIAgentError(
                    "the any-llm adapter is not installed; install ACR dependencies "
                    "with openai-agents[any-llm]"
                ) from exc
            from .responses import normalize_responses_input

            class NormalizedAnyLLMModel(AnyLLMModel):
                def _sanitize_any_llm_responses_input(self, list_input: list[Any]) -> list[Any]:
                    cleaned = super()._sanitize_any_llm_responses_input(list_input)
                    return normalize_responses_input(cleaned)

            model = NormalizedAnyLLMModel(
                model=model_name,
                base_url=self.config.provider.base_url,
                api_key=self.config.provider.api_key,
                api=self.config.wire_api,
            )
            return model, model

        # RunConfig.validate() rejects this before execution. Keep the adapter
        # boundary fail-closed if a custom config object bypasses validation.
        raise OpenAIAgentError(f"unsupported provider adapter: {adapter}")

    def _build_retry_settings(self) -> Any:
        from agents import ModelRetrySettings, RetryDecision, retry_policies

        def upstream_http_error(context: Any) -> Any:
            # Some relays report transient upstream failures as bad requests.
            if context.normalized.status_code == 400 and _http_error_type(context.error) == "upstream_error":
                return RetryDecision(retry=True, reason="upstream error reported as HTTP 400")
            return False

        base_policy = retry_policies.any(
            retry_policies.provider_suggested(),
            retry_policies.network_error(),
            retry_policies.retry_after(),
            retry_policies.http_status((408, 409, 429, 500, 502, 503, 504)),
            upstream_http_error,
        )

        async def policy(context: Any) -> Any:
            if is_non_retryable_chatgpt_error(context.error):
                return RetryDecision(retry=False, reason="ChatGPT request cannot be retried")
            return await base_policy(context)

        return ModelRetrySettings(
            max_retries=self.config.model_retries,
            backoff={
                "initial_delay": self.config.model_retry_initial_delay,
                "max_delay": self.config.model_retry_max_delay,
                "multiplier": self.config.model_retry_multiplier,
                "jitter": self.config.model_retry_jitter,
            },
            policy=policy if self._chatgpt_session else base_policy,
        )

    def _reasoning_effort_for(self, role: str) -> str:
        if role == "persona":
            return self.config.reasoning_effort
        return self.config.postprocess_reasoning_effort

    @staticmethod
    def _event(sink, event: AgentEvent) -> None:
        if sink is not None:
            sink(event)


def _sha(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()
