from __future__ import annotations

import asyncio
import copy
import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import Mock, patch

import httpx

from acr.agents.factories import AgentFactory
from acr.agents.openai_agents import OpenAIAgentsBackend, sdk_trace_context
from acr.agents.openai_agents.protocol import OpenAIAgentError
from acr.agents.openai_agents.responses import normalize_responses_input
from acr.agents.protocol import AgentRequest, CancellationToken
from acr.agents.retry import run_with_retries
from acr.config import ProviderConfig, RunConfig
from acr.core.contracts import (
    CommentsEnvelope,
    ConsolidationResult,
    GraderEnvelope,
    SummaryResult,
    VerificationEnvelope,
)
from acr.core.events import EventLogger
from acr.core.invocations import AgentInput, AgentInstructions
from acr.tools.builtin import default_provider
from acr.tools.protocol import ToolBroker
from .chatgpt_helpers import MockSession, mock_chatgpt_client, sse_bytes


class ResponsesTests(unittest.TestCase):
    def test_unknown_metadata_is_removed_from_protocol_envelopes(self):
        expected = [{
            "type": "reasoning", "id": "reasoning-1", "status": "completed",
            "summary": [{"type": "summary_text", "text": "Investigation."}],
            "encrypted_content": "opaque reasoning state",
        }, {
            "type": "message", "id": "message-1", "role": "assistant",
            "status": "completed", "phase": "commentary",
            "content": [{"type": "output_text", "text": "Checking.", "annotations": [{
                "type": "url_citation", "url": "https://example.invalid", "title": "Reference",
                "start_index": 0, "end_index": 2,
            }]}],
        }]
        incoming = copy.deepcopy(expected)
        for item in incoming:
            item.update(quality="high", relay_metadata={"anything": True})
        incoming[0]["summary"][0]["vendor_extra"] = True
        incoming[1]["content"][0]["vendor_extra"] = True
        incoming[1]["content"][0]["annotations"][0]["vendor_extra"] = True
        original = copy.deepcopy(incoming)
        self.assertEqual(normalize_responses_input(incoming), expected)
        self.assertEqual(incoming, original)

    def test_tool_payloads_and_call_ids_are_preserved(self):
        payload = json.dumps({"quality": "business data", "provider_data": None, "type": "message"})
        expected = [{
            "type": "function_call", "name": "inspect_code", "call_id": "call-1", "arguments": payload,
        }, {
            "type": "function_call_output", "call_id": "call-1", "output": payload,
        }]
        incoming = [{**item, "relay_extra": "discard"} for item in expected]
        self.assertEqual(normalize_responses_input(incoming), expected)

    def test_core_fields_are_not_invented_or_coerced(self):
        items = [{
            "type": "function_call", "name": "inspect_code", "arguments": {"quality": "opaque"},
            "relay_extra": "discard",
        }]
        self.assertEqual(normalize_responses_input(items), [{
            "type": "function_call", "name": "inspect_code", "arguments": {"quality": "opaque"},
        }])
        unknown = [{"type": "unknown_protocol_item", "relay_extra": True}]
        self.assertEqual(normalize_responses_input(unknown), unknown)

    def test_metadata_does_not_break_a_second_model_request(self):
        for stream in (True, False):
            with self.subTest(stream=stream):
                self._check_second_model_request(stream=stream)

    def _check_second_model_request(self, *, stream: bool):
        from agents import function_tool
        from openai.types.responses import Response, ResponseCompletedEvent, ResponseFunctionToolCall, ResponseOutputMessage, ResponseOutputText, ResponseReasoningItem

        tool_values = []
        payload = json.dumps({"quality": "business data", "provider_data": None})

        @function_tool
        def inspect_code(quality: str) -> str:
            tool_values.append(quality)
            return payload

        replies = [Response.model_construct(
            id="response-1", status="completed", usage=None,
            output=[
                ResponseReasoningItem(
                    type="reasoning", id="reasoning-1", summary=[], encrypted_content="opaque state",
                    quality="high", relay_metadata=True,
                ),
                ResponseFunctionToolCall(
                    type="function_call", name="inspect_code", call_id="call-1",
                    arguments='{"quality": "business data"}', relay_metadata=True,
                ),
            ],
        ), Response.model_construct(
            id="response-2", status="completed", usage=None,
            output=[ResponseOutputMessage(
                id="message-1", type="message", role="assistant", status="completed",
                content=[ResponseOutputText(type="output_text", text='{"comments": []}', annotations=[])],
            )],
        )]
        requests = []

        async def respond(*, request_kwargs, transport_kwargs):
            requests.append(request_kwargs)
            self.assertIs(request_kwargs["stream"], stream)
            reply = replies[len(requests) - 1]
            if not stream:
                return reply

            async def events():
                yield ResponseCompletedEvent(type="response.completed", sequence_number=0, response=reply)

            return events()

        with patch.dict(os.environ, {"ACR_TEST_API_KEY": "test-only"}, clear=True):
            backend = OpenAIAgentsBackend(RunConfig(
                review_model="openai/test-model", tracing_enabled=False, stream=stream,
                provider=ProviderConfig(adapter="any-llm", api_key_env="ACR_TEST_API_KEY"),
            ), broker=Mock())
            model, resource = backend._build_model("openai/test-model")
            with (
                patch.object(backend, "_build_model", return_value=(model, resource)),
                patch("acr.agents.openai_agents.backend.function_tools", return_value=[inspect_code]),
                patch.object(model, "_call_any_llm_responses", side_effect=respond),
            ):
                response = asyncio.run(backend.run(AgentRequest("persona", "Review the code.", "code", CommentsEnvelope)))

        self.assertEqual(response.value.model_dump(), {"comments": []})
        self.assertEqual(tool_values, ["business data"])
        self.assertEqual(len(requests), 2)
        history = requests[1]["input"]
        self.assertTrue(all("quality" not in item and "relay_metadata" not in item for item in history))
        reasoning = next(item for item in history if item.get("type") == "reasoning")
        self.assertEqual(reasoning["encrypted_content"], "opaque state")
        call = next(item for item in history if item.get("type") == "function_call")
        result = next(item for item in history if item.get("type") == "function_call_output")
        self.assertEqual(call["call_id"], result["call_id"])
        self.assertEqual(json.loads(call["arguments"]), {"quality": "business data"})
        self.assertEqual(result["output"], payload)


def _completed_response(
    response_id: str,
    output: list[dict],
    *,
    model: str = "custom-review-model",
    input_tokens: int = 10,
    output_tokens: int = 5,
) -> dict:
    return {
        "id": response_id,
        "object": "response",
        "created_at": 1700000000,
        "status": "completed",
        "model": model,
        "error": None,
        "incomplete_details": None,
        "instructions": None,
        "metadata": None,
        "output": output,
        "parallel_tool_calls": True,
        "temperature": None,
        "tool_choice": "auto",
        "tools": [],
        "top_p": None,
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": {"cached_tokens": 2},
            "output_tokens": output_tokens,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": input_tokens + output_tokens,
        },
    }


class ChatGPTResponsesProtocolTests(unittest.TestCase):
    def test_chatgpt_two_turn_tool_replay_headers_isolation_and_encrypted_reasoning(self):
        with tempfile.TemporaryDirectory() as temp:
            repo = Path(temp) / "repo"
            repo.mkdir()
            (repo / "sample.rs").write_text("fn main() {}\n", encoding="utf-8")
            logs = Path(temp) / "logs"
            logs.mkdir()

            captured: list[tuple[httpx.Request, dict]] = []

            async def handler(request: httpx.Request) -> httpx.Response:
                body = json.loads(request.content.decode("utf-8"))
                captured.append((request, body))
                if len(captured) == 1:
                    reply = _completed_response(
                        "resp_1",
                        [
                            {
                                "id": "rs_1",
                                "type": "reasoning",
                                "summary": [],
                                "encrypted_content": "enc_reasoning_blob_1",
                                "status": "completed",
                            },
                            {
                                "id": "fc_1",
                                "type": "function_call",
                                "call_id": "call_1",
                                "name": "source_read",
                                "namespace": "acr",
                                "arguments": json.dumps(
                                    {"ranges": [{"path": "sample.rs", "start": 1, "end": 5}]}
                                ),
                                "status": "completed",
                            },
                        ],
                        model=body["model"],
                        input_tokens=11,
                        output_tokens=4,
                    )
                else:
                    reply = _completed_response(
                        "resp_2",
                        [
                            {
                                "id": "msg_1",
                                "type": "message",
                                "role": "assistant",
                                "status": "completed",
                                "content": [
                                    {
                                        "type": "output_text",
                                        "text": json.dumps({"comments": []}),
                                        "annotations": [],
                                    }
                                ],
                            }
                        ],
                        model=body["model"],
                        input_tokens=19,
                        output_tokens=6,
                    )
                return httpx.Response(
                    200,
                    headers={"content-type": "text/event-stream"},
                    content=sse_bytes([{"type": "response.completed", "sequence_number": 0, "response": reply}]),
                )

            session = MockSession(("chatgpt-tok-1", "chatgpt-tok-2"))
            config = RunConfig(
                review_model="custom-review-model",
                postprocess_model="custom-postprocess-model",
                wire_api="responses",
                stream=True,
                tracing_enabled=True,
                provider=ProviderConfig(adapter="chatgpt", adapter_source="env"),
            )
            broker = ToolBroker(default_provider(repo))
            factory = AgentFactory(config)
            invocation = factory.persona(
                AgentInstructions(("development",), "Stable persona instructions.", "test-v1"),
                AgentInput.from_text("Review sample.rs"),
                persona="development",
            )
            env = {
                "ACR_API_KEY": "relay-secret-ignored",
                "ACR_BASE_URL": "https://relay.invalid/v1",
                "OPENAI_API_KEY": "legacy-secret-ignored",
                "OPENAI_BASE_URL": "https://legacy.invalid/v1",
                "OPENAI_ORG_ID": "org_should_not_send",
                "OPENAI_PROJECT_ID": "proj_should_not_send",
            }
            stderr_buf = io.StringIO()
            logger = EventLogger(logs, "trace-chatgpt")
            with (
                patch.dict(os.environ, env, clear=True),
                mock_chatgpt_client(handler),
                redirect_stderr(stderr_buf),
            ):
                backend = OpenAIAgentsBackend(config, broker=broker, chatgpt_session=session)
                with sdk_trace_context(logger, config):
                    response = asyncio.run(backend.run(AgentRequest.from_invocation(invocation)))

            self.assertEqual(response.value.model_dump(), {"comments": []})
            self.assertEqual(session.calls, 2)
            self.assertEqual(len(captured), 2)
            self.assertEqual(response.usage["input"], 30)
            self.assertEqual(response.usage["output"], 10)
            self.assertEqual(response.usage["total"], 40)
            self.assertEqual(response.usage["turns"], 2)
            self.assertEqual(response.usage["tool_calls"], 1)
            self.assertIn("Using ChatGPT plan", stderr_buf.getvalue())
            self.assertNotIn("relay.invalid", stderr_buf.getvalue())

            req1, body1 = captured[0]
            req2, body2 = captured[1]
            self.assertEqual(str(req1.url), "https://api.openai.com/v1/responses")
            self.assertEqual(req1.headers["authorization"], "Bearer chatgpt-tok-1")
            self.assertEqual(req2.headers["authorization"], "Bearer chatgpt-tok-2")
            for req in (req1, req2):
                lower_headers = {k.lower() for k in req.headers.keys()}
                self.assertNotIn("openai-organization", lower_headers)
                self.assertNotIn("openai-project", lower_headers)
                self.assertNotIn("openai-admin-key", lower_headers)

            for body in (body1, body2):
                self.assertEqual(body["model"], "custom-review-model")
                self.assertIs(body["store"], False)
                self.assertIs(body["stream"], True)
                self.assertIn("reasoning.encrypted_content", body.get("include", []))
                self.assertNotIn("previous_response_id", body)
                self.assertNotIn("metadata", body)
                self.assertNotIn("max_output_tokens", body)
                self.assertIsInstance(body["input"], list)
                self.assertFalse(any(item.get("role") == "system" for item in body["input"] if isinstance(item, dict)))

            # First request puts persona tools under the `acr` namespace.
            namespaces = [tool for tool in body1.get("tools", []) if tool.get("type") == "namespace"]
            self.assertEqual(len(namespaces), 1)
            self.assertEqual(namespaces[0]["name"], "acr")
            tool_names = {tool["name"] for tool in namespaces[0]["tools"]}
            self.assertIn("source_read", tool_names)
            self.assertEqual(len(tool_names), 6)

            # Second request replays encrypted reasoning, namespaced call, and real broker output.
            history = body2["input"]
            reasoning = next(item for item in history if item.get("type") == "reasoning")
            self.assertEqual(reasoning["encrypted_content"], "enc_reasoning_blob_1")
            call_item = next(item for item in history if item.get("type") == "function_call")
            self.assertEqual(call_item["namespace"], "acr")
            self.assertEqual(call_item["name"], "source_read")
            self.assertEqual(call_item["call_id"], "call_1")
            output_item = next(item for item in history if item.get("type") == "function_call_output")
            self.assertEqual(output_item["call_id"], "call_1")
            self.assertIn("fn main() {}", output_item["output"])

            # Sensitive content and tokens are absent from local SDK traces in ChatGPT mode.
            trace_text = (logs / "sdk-trace.jsonl").read_text(encoding="utf-8")
            self.assertNotIn("chatgpt-tok-1", trace_text)
            self.assertNotIn("chatgpt-tok-2", trace_text)
            self.assertNotIn("Stable persona instructions.", trace_text)
            self.assertNotIn("Review sample.rs", trace_text)
            self.assertNotIn("enc_reasoning_blob_1", trace_text)

    def test_chatgpt_all_five_structured_outputs_and_custom_stage_models(self):
        seen_models: list[tuple[str, str, list]] = []
        payloads = [
            ("persona", CommentsEnvelope, {"comments": []}),
            ("verification", VerificationEnvelope, {"items": []}),
            ("consolidation", ConsolidationResult, {"shared_fixes": {"s1": "fix"}, "comment_updates": {}}),
            ("summary", SummaryResult, {"summary": "Clean review."}),
            ("grader", GraderEnvelope, {"results": [{"defect": 1, "status": "caught", "reason": "matched"}]}),
        ]
        reply_iter = iter(payloads)

        async def handler(request: httpx.Request) -> httpx.Response:
            self.assertEqual(str(request.url), "https://api.openai.com/v1/responses")
            body = json.loads(request.content.decode("utf-8"))
            role, _schema, data = next(reply_iter)
            seen_models.append((role, body["model"], body.get("tools", [])))
            reply = _completed_response(
                f"resp_{role}",
                [
                    {
                        "id": f"msg_{role}",
                        "type": "message",
                        "role": "assistant",
                        "status": "completed",
                        "content": [
                            {"type": "output_text", "text": json.dumps(data), "annotations": []}
                        ],
                    }
                ],
                model=body["model"],
            )
            return httpx.Response(
                200,
                headers={"content-type": "text/event-stream"},
                content=sse_bytes([{"type": "response.completed", "sequence_number": 0, "response": reply}]),
            )

        config = RunConfig(
            review_model="stage-review-model",
            postprocess_model="stage-postprocess-model",
            wire_api="responses",
            stream=True,
            tracing_enabled=False,
            provider=ProviderConfig(adapter="chatgpt"),
        )
        factory = AgentFactory(config)
        with tempfile.TemporaryDirectory() as temp:
            broker = ToolBroker(default_provider(Path(temp)))
            requests = [
                AgentRequest.from_invocation(
                    factory.persona(
                        AgentInstructions(("development",), "Review.", "v1"),
                        AgentInput.from_text("input"),
                        persona="development",
                    )
                ),
                AgentRequest.from_invocation(factory.verification("{}")),
                AgentRequest.from_invocation(factory.consolidation("{}")),
                AgentRequest.from_invocation(factory.summary("{}")),
                AgentRequest.from_invocation(factory.grader("{}")),
            ]
            with (
                patch.dict(os.environ, {}, clear=True),
                mock_chatgpt_client(handler),
                redirect_stderr(io.StringIO()),
            ):
                backend = OpenAIAgentsBackend(config, broker=broker, chatgpt_session=MockSession())
                results = [asyncio.run(backend.run(req)) for req in requests]

        self.assertIsInstance(results[0].value, CommentsEnvelope)
        self.assertIsInstance(results[1].value, VerificationEnvelope)
        self.assertIsInstance(results[2].value, ConsolidationResult)
        self.assertIsInstance(results[3].value, SummaryResult)
        self.assertIsInstance(results[4].value, GraderEnvelope)
        self.assertEqual(
            [(role, model) for role, model, _tools in seen_models],
            [
                ("persona", "stage-review-model"),
                ("verification", "stage-postprocess-model"),
                ("consolidation", "stage-postprocess-model"),
                ("summary", "stage-postprocess-model"),
                ("grader", "stage-postprocess-model"),
            ],
        )
        # Grader/consolidation/summary have no tools and must not send an empty namespace.
        for role, _model, tools in seen_models:
            if role in {"consolidation", "summary", "grader"}:
                self.assertEqual(tools, [], role)

    def test_chatgpt_does_not_follow_redirects_or_switch_unavailable_model(self):
        calls = 0

        async def redirect_handler(request: httpx.Request) -> httpx.Response:
            nonlocal calls
            calls += 1
            return httpx.Response(307, headers={"Location": "https://evil.invalid/v1/responses"})

        config = RunConfig(
            review_model="missing-model",
            wire_api="responses",
            stream=True,
            tracing_enabled=False,
            model_retries=2,
            provider=ProviderConfig(adapter="chatgpt"),
        )
        with (
            patch.dict(os.environ, {}, clear=True),
            mock_chatgpt_client(redirect_handler),
            redirect_stderr(io.StringIO()),
        ):
            backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
            with self.assertRaises(OpenAIAgentError):
                asyncio.run(backend.run(AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="missing-model")))
        self.assertEqual(calls, 1)

        model_calls: list[str] = []

        async def not_found_handler(request: httpx.Request) -> httpx.Response:
            body = json.loads(request.content.decode("utf-8"))
            model_calls.append(body["model"])
            return httpx.Response(
                404,
                headers={"x-request-id": "req_404"},
                json={"error": {"code": "model_not_found", "message": "Model not available", "param": "model"}},
            )

        with (
            patch.dict(os.environ, {}, clear=True),
            mock_chatgpt_client(not_found_handler),
            redirect_stderr(io.StringIO()),
        ):
            backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
            with self.assertRaises(OpenAIAgentError) as ctx:
                asyncio.run(backend.run(AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="missing-model")))
        self.assertEqual(model_calls, ["missing-model"])
        self.assertFalse(ctx.exception.retryable)
        self.assertIn("agent.persona_review.model", str(ctx.exception))
        self.assertIn("req_404", str(ctx.exception))

    def test_chatgpt_retries_transient_errors_but_not_invalid_requests(self):
        config = RunConfig(
            provider=ProviderConfig(adapter="chatgpt"), tracing_enabled=False,
            model_retries=1, model_retry_initial_delay=0, retries=2,
        )
        request = AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="m")
        for kind, code, expected_calls in (
            ("error", "invalid_request_error", 1),
            ("response.failed", "invalid_prompt", 1),
            ("response.failed", "server_error", 3),
            ("http", "invalid_request_error", 1),
        ):
            with self.subTest(kind=kind, code=code):
                error = {"code": code, "message": "Request failed"}

                def handler(_request: httpx.Request) -> httpx.Response:
                    if kind == "http":
                        # The permanent error code takes precedence over a retryable status.
                        return httpx.Response(503, json={"error": error})
                    event = {"type": kind, "sequence_number": 0}
                    if kind == "error":
                        event.update(error, param="input")
                    else:
                        event["response"] = {**_completed_response("resp_fail", []), "status": "failed", "error": error}
                    return httpx.Response(200, headers={"content-type": "text/event-stream"}, content=sse_bytes([event]))

                send = Mock(side_effect=handler)
                with patch.dict(os.environ, {}, clear=True), mock_chatgpt_client(send), redirect_stderr(io.StringIO()):
                    backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
                    with self.assertRaises(OpenAIAgentError) as ctx:
                        asyncio.run(run_with_retries(lambda: backend.run(request), config.retries))
                self.assertEqual(ctx.exception.code, code)
                self.assertEqual(send.call_count, expected_calls)

    def test_chatgpt_rejects_failed_incomplete_and_truncated_streams_and_handles_cancel(self):
        for case_name, content in (
            (
                "failed",
                sse_bytes(
                    [
                        {
                            "type": "response.failed",
                            "sequence_number": 0,
                            "response": {
                                **_completed_response("resp_fail", []),
                                "status": "failed",
                                "error": {"code": "server_error", "message": "backend failure"},
                            },
                        }
                    ]
                ),
            ),
            (
                "incomplete",
                sse_bytes(
                    [
                        {
                            "type": "response.incomplete",
                            "sequence_number": 0,
                            "response": {
                                **_completed_response("resp_inc", []),
                                "status": "incomplete",
                                "incomplete_details": {"reason": "max_output_tokens"},
                            },
                        }
                    ]
                ),
            ),
            (
                "truncated",
                sse_bytes(
                    [
                        {
                            "type": "response.created",
                            "sequence_number": 0,
                            "response": {
                                **_completed_response("resp_t", [], model="m"),
                                "status": "in_progress",
                                "usage": None,
                            },
                        }
                    ]
                ),
            ),
        ):
            with self.subTest(case=case_name):
                async def handler(request: httpx.Request, payload=content) -> httpx.Response:
                    return httpx.Response(200, headers={"content-type": "text/event-stream"}, content=payload)

                config = RunConfig(
                    wire_api="responses",
                    stream=True,
                    tracing_enabled=False,
                    model_retries=0,
                    provider=ProviderConfig(adapter="chatgpt"),
                )
                with (
                    patch.dict(os.environ, {}, clear=True),
                    mock_chatgpt_client(handler),
                    redirect_stderr(io.StringIO()),
                ):
                    backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
                    with self.assertRaises(OpenAIAgentError):
                        asyncio.run(backend.run(AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="m")))

        # Cancellation stops active stream and closes HTTP resource.
        started = asyncio.Event()
        closed = False
        created_chunk = sse_bytes(
            [
                {
                    "type": "response.created",
                    "sequence_number": 0,
                    "response": {
                        **_completed_response("resp_slow", [], model="m"),
                        "status": "in_progress",
                        "usage": None,
                    },
                }
            ]
        )

        class SlowStream(httpx.AsyncByteStream):
            async def __aiter__(self):
                nonlocal closed
                started.set()
                try:
                    yield created_chunk
                    await asyncio.sleep(10)
                finally:
                    closed = True

            async def aclose(self) -> None:
                nonlocal closed
                closed = True

        async def slow_handler(_request: httpx.Request) -> httpx.Response:
            return httpx.Response(200, headers={"content-type": "text/event-stream"}, stream=SlowStream())

        async def run_cancel():
            config = RunConfig(
                wire_api="responses",
                stream=True,
                tracing_enabled=False,
                model_retries=0,
                provider=ProviderConfig(adapter="chatgpt"),
            )
            token = CancellationToken()
            with (
                patch.dict(os.environ, {}, clear=True),
                mock_chatgpt_client(slow_handler),
                redirect_stderr(io.StringIO()),
            ):
                backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
                task = asyncio.create_task(
                    backend.run(AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="m"), cancellation=token)
                )
                await asyncio.wait_for(started.wait(), timeout=2.0)
                token.cancel()
                with self.assertRaises(asyncio.CancelledError):
                    await asyncio.wait_for(task, timeout=2.0)

        asyncio.run(run_cancel())
        self.assertTrue(closed)
