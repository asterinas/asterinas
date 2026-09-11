from __future__ import annotations

import asyncio
import inspect
import io
import os
import tempfile
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import httpx

from acr import run_review as review_cli
from acr.agents.openai_agents import OpenAIAgentsBackend
from acr.agents.openai_agents.chatgpt import (
    CHATGPT_USAGE_URL,
    QUOTA_EXCEEDED_ERROR_CODE,
)
from acr.agents.openai_agents.chatgpt_auth import ChatGPTSession
from acr.agents.openai_agents.chatgpt_store import PLAN_USAGE_SCOPE, ChatGPTAuthRecord, ChatGPTCredentialStore
from acr.agents.openai_agents.protocol import OpenAIAgentError, ProviderErrorInfo
from acr.agents.protocol import AbortRunError, AgentRequest, AgentResponse, CancellationToken
from acr.agents.retry import run_with_retries
from acr.benchmark import runner as benchmark_cli
from acr.benchmark.runner import BenchmarkProblem
from acr.config import ProviderConfig, RunConfig
from acr.core.contracts import CommentsEnvelope
from acr.core.scheduler import PassScheduler
from .chatgpt_helpers import MockSession, mock_chatgpt_client, sse_bytes


class ProviderErrorInfoTests(unittest.TestCase):
    def test_only_bounded_identifiers_reach_error_details(self):
        for value in ("private input", "code\n", "x" * 129, 42):
            with self.subTest(value=value):
                fields = dict.fromkeys(("code", "error", "type", "param"), value)
                info = ProviderErrorInfo.from_payload({"error": fields}, status_code=400, request_id=value)
                self.assertEqual(info, ProviderErrorInfo(status_code=400))

        info = ProviderErrorInfo.from_payload(
            {"error": "invalid_request_error", "type": "upstream_error", "param": "input.text"},
            request_id="req-123",
        )
        self.assertEqual(info, ProviderErrorInfo(
            code="invalid_request_error", error_type="upstream_error", param="input.text", request_id="req-123",
        ))


class ChatGPTQuotaAbortTests(unittest.TestCase):
    def test_http_429_quota_exceeded_aborts_with_zero_retries_while_ordinary_429_is_not_quota(self):
        from agents import ModelRetryNormalizedError, RetryPolicyContext

        config = RunConfig(
            wire_api="responses",
            stream=True,
            tracing_enabled=False,
            model_retries=6,
            retries=2,
            provider=ProviderConfig(adapter="chatgpt"),
        )
        quota_calls = 0

        async def quota_429_handler(_request: httpx.Request) -> httpx.Response:
            nonlocal quota_calls
            quota_calls += 1
            return httpx.Response(
                429,
                headers={"x-request-id": "req_quota_429"},
                json={
                    "error": {
                        "code": QUOTA_EXCEEDED_ERROR_CODE,
                        "message": "ChatGPT plan usage limit reached for this app",
                    }
                },
            )

        with (
            patch.dict(os.environ, {}, clear=True),
            mock_chatgpt_client(quota_429_handler),
            redirect_stderr(io.StringIO()),
        ):
            backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
            with self.assertRaises(AbortRunError) as ctx:
                asyncio.run(
                    run_with_retries(
                        lambda: backend.run(
                            AgentRequest("persona", "Review.", "code", CommentsEnvelope, persona="security", model="m")
                        ),
                        config.retries,
                    )
                )
        self.assertEqual(quota_calls, 1)
        self.assertEqual(ctx.exception.code, QUOTA_EXCEEDED_ERROR_CODE)
        self.assertIn("req_quota_429", str(ctx.exception))
        self.assertIn(CHATGPT_USAGE_URL, str(ctx.exception))
        self.assertIn("security", str(ctx.exception))

        # Ordinary HTTP 429 is NOT treated as plan quota abort.
        policy = backend._build_retry_settings().policy
        ordinary_error = RuntimeError("rate limited")
        ordinary_error.status_code = 429
        ordinary_error.body = {"error": {"code": "rate_limit_exceeded", "message": "Slow down"}}
        decision = policy(
            RetryPolicyContext(
                error=ordinary_error,
                attempt=1,
                max_retries=6,
                stream=True,
                normalized=ModelRetryNormalizedError(status_code=429),
            )
        )
        if inspect.isawaitable(decision):
            decision = asyncio.run(decision)
        self.assertTrue(decision.retry)

        async def ordinary_429_handler(_request: httpx.Request) -> httpx.Response:
            return httpx.Response(
                429,
                json={"error": {"code": "rate_limit_exceeded", "message": "Slow down"}},
            )

        no_retry_cfg = RunConfig(
            wire_api="responses",
            stream=True,
            tracing_enabled=False,
            model_retries=0,
            provider=ProviderConfig(adapter="chatgpt"),
        )
        with (
            patch.dict(os.environ, {}, clear=True),
            mock_chatgpt_client(ordinary_429_handler),
            redirect_stderr(io.StringIO()),
        ):
            b2 = OpenAIAgentsBackend(no_retry_cfg, chatgpt_session=MockSession())
            with self.assertRaises(OpenAIAgentError) as ord_ctx:
                asyncio.run(b2.run(AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="m")))
            self.assertNotIsInstance(ord_ctx.exception, AbortRunError)
            self.assertTrue(ord_ctx.exception.retryable)

    def test_stream_response_failed_quota_exceeded_aborts_with_zero_retries(self):
        calls = 0

        async def stream_quota_handler(_request: httpx.Request) -> httpx.Response:
            nonlocal calls
            calls += 1
            event = {
                "type": "response.failed",
                "sequence_number": 0,
                "response": {
                    "id": "resp_quota",
                    "object": "response",
                    "created_at": 1700000000,
                    "status": "failed",
                    "model": "m",
                    "error": {
                        "code": QUOTA_EXCEEDED_ERROR_CODE,
                        "message": "Usage limit reached in stream",
                    },
                    "incomplete_details": None,
                    "instructions": None,
                    "metadata": None,
                    "output": [],
                    "parallel_tool_calls": True,
                    "temperature": None,
                    "tool_choice": "auto",
                    "tools": [],
                    "top_p": None,
                },
            }
            return httpx.Response(200, headers={"content-type": "text/event-stream"}, content=sse_bytes([event]))

        config = RunConfig(
            wire_api="responses",
            stream=True,
            tracing_enabled=False,
            model_retries=6,
            retries=2,
            provider=ProviderConfig(adapter="chatgpt"),
        )
        with (
            patch.dict(os.environ, {}, clear=True),
            mock_chatgpt_client(stream_quota_handler),
            redirect_stderr(io.StringIO()),
        ):
            backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
            with self.assertRaises(AbortRunError) as ctx:
                asyncio.run(
                    run_with_retries(
                        lambda: backend.run(AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="m")),
                        config.retries,
                    )
                )
        self.assertEqual(calls, 1)
        self.assertEqual(ctx.exception.code, QUOTA_EXCEEDED_ERROR_CODE)
        self.assertIn(CHATGPT_USAGE_URL, str(ctx.exception))

    def test_http_401_aborts_without_deleting_credentials_or_refresh_loop(self):
        with tempfile.TemporaryDirectory() as temp:
            store = ChatGPTCredentialStore(Path(temp) / "chatgpt.json")
            store.save(
                ChatGPTAuthRecord(
                    ext_agent_host_id="urn:uuid:11111111-1111-4111-8111-111111111111",
                    client_id="client-1",
                    subject="user-123",
                    access_token="valid-local-tok",
                    refresh_token="valid-refresh-tok",
                    scope=("openid", PLAN_USAGE_SCOPE),
                    expires_at=time.time() + 3600,
                )
            )
            api_calls = 0

            async def handler(_request: httpx.Request) -> httpx.Response:
                nonlocal api_calls
                api_calls += 1
                return httpx.Response(401, json={"error": {"code": "invalid_api_key", "message": "Unauthorized"}})

            config = RunConfig(
                wire_api="responses",
                stream=True,
                tracing_enabled=False,
                model_retries=4,
                provider=ProviderConfig(adapter="chatgpt"),
            )
            session = ChatGPTSession(store)
            with (
                patch.dict(os.environ, {}, clear=True),
                mock_chatgpt_client(handler),
                redirect_stderr(io.StringIO()),
            ):
                backend = OpenAIAgentsBackend(config, chatgpt_session=session)
                with self.assertRaises(AbortRunError):
                    asyncio.run(backend.run(AgentRequest("persona", "Review.", "code", CommentsEnvelope, model="m")))
            self.assertEqual(api_calls, 1)
            preserved = store.load()
            self.assertEqual(preserved.access_token, "valid-local-tok")
            self.assertEqual(preserved.refresh_token, "valid-refresh-tok")

    def test_scheduler_cancels_running_siblings_and_skips_queued_personas_on_quota_abort(self):
        started: list[str] = []
        attempts: dict[str, int] = {}
        cancelled_personas: list[str] = []
        both_running = asyncio.Event()

        class QuotaBackend:
            async def run(self, request: AgentRequest, *, event_sink=None, cancellation: CancellationToken | None = None):
                persona = request.persona or request.role
                started.append(persona)
                attempts[persona] = attempts.get(persona, 0) + 1
                if len(started) >= 2:
                    both_running.set()
                if persona == "maintainability":
                    await asyncio.wait_for(both_running.wait(), timeout=2.0)
                    raise AbortRunError(
                        f"ACR reached its ChatGPT plan usage limit. {CHATGPT_USAGE_URL}",
                        code=QUOTA_EXCEEDED_ERROR_CODE,
                    )
                try:
                    if cancellation is not None:
                        await cancellation.wait()
                        raise asyncio.CancelledError
                    await asyncio.sleep(10)
                except asyncio.CancelledError:
                    cancelled_personas.append(persona)
                    raise

        personas = ("maintainability", "development", "security", "hardware", "documentation")
        prompts = {persona: "===== REVIEW INPUT =====\ninput" for persona in personas}
        config = RunConfig(backend="fake", per_persona_context="yes", max_concurrency=2, retries=2)
        scheduler = PassScheduler(QuotaBackend(), config)
        with self.assertRaises(AbortRunError) as ctx:
            asyncio.run(scheduler.run(prompts, personas))

        self.assertEqual(ctx.exception.code, QUOTA_EXCEEDED_ERROR_CODE)
        self.assertEqual(set(started), {"maintainability", "development"})
        self.assertEqual(attempts, {"maintainability": 1, "development": 1})
        self.assertEqual(cancelled_personas, ["development"])

    def test_review_cli_exits_2_skips_postprocess_and_reports_quota_once(self):
        called_roles: list[str] = []

        class QuotaReviewBackend:
            async def run(self, request: AgentRequest, *, event_sink=None, cancellation=None):
                called_roles.append(request.role)
                raise AbortRunError(
                    f"ACR reached its ChatGPT plan usage limit during persona; check {CHATGPT_USAGE_URL}",
                    code=QUOTA_EXCEEDED_ERROR_CODE,
                )

        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            output = root / "review.md"
            acr_root = Path(__file__).resolve().parents[1]
            repo_root = acr_root.parents[1]
            err = io.StringIO()
            with (
                patch.dict(
                    os.environ,
                    {"ACR_LOG_ROOT": str(root / "logs"), "ACR_GUIDELINE_ROOT": str(repo_root)},
                    clear=False,
                ),
                patch("acr.core.orchestrator.create_backend", return_value=QuotaReviewBackend()),
                redirect_stderr(err),
            ):
                old_cwd = Path.cwd()
                try:
                    os.chdir(repo_root)
                    exit_code = review_cli.main(
                        [
                            "files",
                            "README.md",
                            str(output),
                            "--config",
                            str(acr_root / "tests" / "acr.fake.toml"),
                            "--overwrite",
                        ]
                    )
                finally:
                    os.chdir(old_cwd)

            self.assertEqual(exit_code, 2)
            self.assertFalse(output.exists())
            self.assertEqual(called_roles, ["persona"])
            self.assertEqual(err.getvalue().count(CHATGPT_USAGE_URL), 1)

    def test_benchmark_cli_aborts_review_and_grader_quota_cleanly(self):
        p1 = BenchmarkProblem.from_mapping(
            {
                "problem_id": "0001-first",
                "source": "test",
                "commit": "a" * 40,
                "review_mode": {"files": ["README.md"]},
                "defects": [
                    {
                        "target": {"kind": "file", "path": "README.md"},
                        "persona": "documentation",
                        "grounding": "Test",
                        "severity": "minor",
                        "desc": "desc",
                        "expectation": "expect",
                        "fix": "fix",
                    }
                ],
            }
        )
        p2 = p1.model_copy(update={"problem_id": "0002-second", "commit": "b" * 40})
        acr_root = Path(__file__).resolve().parents[1]
        fake_cfg = str(acr_root / "tests" / "acr.fake.toml")

        # Case 1: Quota abort during problem 1 review skips problem 2 and grading.
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp) / "work"
            reviewed: list[str] = []
            grader_called = False

            async def fake_run_problem(problem, config, **_kwargs):
                reviewed.append(problem.problem_id)
                raise AbortRunError(
                    f"ACR reached its ChatGPT plan usage limit during persona; {CHATGPT_USAGE_URL}",
                    code=QUOTA_EXCEEDED_ERROR_CODE,
                )

            def fail_if_grader(*_args, **_kwargs):
                nonlocal grader_called
                grader_called = True
                raise AssertionError("grader must not start after review quota abort")

            err = io.StringIO()
            out = io.StringIO()
            with (
                patch("acr.benchmark.runner.load_problems", return_value=[p1, p2]),
                patch("acr.benchmark.runner.run_problem", side_effect=fake_run_problem),
                patch("acr.benchmark.runner.create_backend", side_effect=fail_if_grader),
                redirect_stdout(out),
                redirect_stderr(err),
            ):
                code = benchmark_cli.main(["--config", fake_cfg, "--work", str(work), "--grade"])
            self.assertEqual(code, 2)
            self.assertEqual(reviewed, ["0001-first"])
            self.assertFalse(grader_called)
            self.assertNotIn("Overall recall:", out.getvalue())
            self.assertEqual(err.getvalue().count(CHATGPT_USAGE_URL), 1)

        # Case 2: Quota abort in grader preserves completed reports, skips remaining grading, omits overall recall.
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp) / "work"
            reports_written: list[Path] = []

            async def ok_run_problem(problem, config, *, output_root=None, timestamp="t", **_kwargs):
                target = (output_root or work) / f"{problem.problem_id}-{timestamp}.review.md"
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(f"# Review {problem.problem_id}\n", encoding="utf-8")
                reports_written.append(target)
                return target

            grader_calls = 0

            class QuotaGraderBackend:
                async def run(self, request: AgentRequest, *, event_sink=None, cancellation=None):
                    nonlocal grader_calls
                    grader_calls += 1
                    if grader_calls == 1:
                        return AgentResponse(
                            value={"results": [{"defect": 1, "status": "caught", "reason": "ok"}]},
                            raw_output='{"results": [{"defect": 1, "status": "caught", "reason": "ok"}]}',
                        )
                    raise AbortRunError(
                        f"ACR reached its ChatGPT plan usage limit during grader; {CHATGPT_USAGE_URL}",
                        code=QUOTA_EXCEEDED_ERROR_CODE,
                    )

            err = io.StringIO()
            out = io.StringIO()
            with (
                patch("acr.benchmark.runner.load_problems", return_value=[p1, p2]),
                patch("acr.benchmark.runner.run_problem", side_effect=ok_run_problem),
                patch("acr.benchmark.runner.create_backend", return_value=QuotaGraderBackend()),
                redirect_stdout(out),
                redirect_stderr(err),
            ):
                code = benchmark_cli.main(["--config", fake_cfg, "--work", str(work), "--grade"])
            self.assertEqual(code, 2)
            self.assertEqual(grader_calls, 2)
            self.assertEqual(len(reports_written), 2)
            self.assertTrue(all(path.is_file() for path in reports_written))
            self.assertNotIn("Overall recall:", out.getvalue())
            self.assertEqual(err.getvalue().count(CHATGPT_USAGE_URL), 1)


if __name__ == "__main__":
    unittest.main()
