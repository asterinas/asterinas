from __future__ import annotations

import asyncio
import io
import os
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import patch

from acr.agents.factories import AgentFactory, persona_request
from acr.agents.fake import FakeBackend
from acr.agents.openai_agents import OpenAIAgentsBackend
from acr.agents.openai_agents.chatgpt import CHATGPT_USAGE_URL, format_billing_notice
from acr.agents.protocol import AbortRunError
from acr.config import ConfigError, ProviderConfig, RunConfig, load_config
from acr.core.invocations import AgentInput, AgentInstructions
from acr.core.scheduler import PassScheduler
from acr.core.state import RunContext
from .chatgpt_helpers import MockSession


class ModelSelectionTests(unittest.TestCase):
    # Profile table, RunConfig field, and environment variable of each model setting.
    STAGES = (
        ("persona_review", "review_model", "ACR_PERSONA_REVIEW_MODEL"),
        ("postprocess", "postprocess_model", "ACR_POSTPROCESS_MODEL"),
    )

    def test_model_settings_have_independent_defaults(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "profile.toml"
            for (table, key, _), (_, other, _) in (self.STAGES, self.STAGES[::-1]):
                with self.subTest(key=key):
                    path.write_text(f'[agent.{table}]\nmodel = "custom-model"\n', encoding="utf-8")
                    with patch.dict(os.environ, {}, clear=True):
                        config = load_config(path)
                    self.assertEqual(getattr(config, key), "custom-model")
                    self.assertEqual(getattr(config, other), "gpt-5.5")

    def test_model_overrides_are_independent(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "profile.toml"
            path.write_text(
                '[agent.persona_review]\nmodel = "review-toml"\n[agent.postprocess]\nmodel = "postprocess-toml"\n',
                encoding="utf-8",
            )
            for (table, key, env), (_, other, _) in (self.STAGES, self.STAGES[::-1]):
                with self.subTest(key=key):
                    with patch.dict(os.environ, {env: "env-model"}, clear=True):
                        config = load_config(path)
                        overridden = load_config(path, overrides={f"agent.{table}.model": "override-model"})
                    self.assertEqual(getattr(config, key), "env-model")
                    self.assertEqual(getattr(overridden, key), "override-model")
                    self.assertEqual(getattr(config, other), f"{other.removesuffix('_model')}-toml")
                    self.assertEqual(getattr(overridden, other), getattr(config, other))

    def test_empty_models_are_rejected(self):
        for table, key, _ in self.STAGES:
            with self.subTest(key=key), self.assertRaisesRegex(ConfigError, f"agent.{table}.model"):
                RunConfig(**{key: " "}).validate()

    def test_legacy_model_setting_has_a_migration_error(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "profile.toml"
            path.write_text('[agent]\nmodel = "legacy-model"\n', encoding="utf-8")
            with patch.dict(os.environ, {}, clear=True):
                with self.assertRaisesRegex(ConfigError, "agent.model is no longer supported"):
                    load_config(path)
            path.write_text("", encoding="utf-8")
            with patch.dict(os.environ, {"ACR_MODEL": "legacy-model"}, clear=True):
                with self.assertRaisesRegex(ConfigError, "ACR_MODEL is no longer supported"):
                    load_config(path)

    def test_factories_select_model_by_role(self):
        config = RunConfig(review_model="review-model", postprocess_model="postprocess-model")
        factory = AgentFactory(config)
        instructions = AgentInstructions(("development",), "Review.", "test-v1")
        review_input = AgentInput.from_text("code")
        review = factory.persona(instructions, review_input, persona="development")
        combined = factory.combined(instructions, review_input, personas=("development", "security"))
        self.assertEqual(review.model, "review-model")
        self.assertEqual(combined.model, "review-model")
        self.assertEqual(persona_request("development", "code", config).model, "review-model")
        for role in ("verification", "consolidation", "summary", "grader"):
            with self.subTest(role=role):
                self.assertEqual(getattr(factory, role)("{}").model, "postprocess-model")
                self.assertEqual(config.model_for(role), "postprocess-model")

    def test_scheduler_uses_review_model_in_both_context_modes(self):
        for mode in ("yes", "no"):
            with self.subTest(mode=mode):
                config = RunConfig(
                    review_model="review-model", postprocess_model="postprocess-model",
                    per_persona_context=mode,
                )
                backend = FakeBackend()
                asyncio.run(PassScheduler(backend, config).run({"development": "code"}, ("development",)))
                self.assertEqual(backend.requests[0].model, "review-model")

    def test_manifest_records_both_models(self):
        with tempfile.TemporaryDirectory() as directory:
            config = RunConfig(
                review_model="review-model", postprocess_model="postprocess-model",
                log_root=Path(directory),
            )
            context = RunContext.create("files README.md review.md", config)
            self.assertEqual(context.manifest["review_model"], "review-model")
            self.assertEqual(context.manifest["postprocess_model"], "postprocess-model")
            self.assertNotIn("model", context.manifest)

    def test_default_profile_remains_any_llm_and_chatgpt_adapter_validates_settings(self):
        with patch.dict(os.environ, {}, clear=True):
            default = load_config()
        self.assertEqual(default.backend, "openai-agents")
        self.assertEqual(default.provider.adapter, "any-llm")
        self.assertEqual(default.provider.adapter_source, "profile")
        self.assertEqual(default.wire_api, "responses")
        self.assertTrue(default.stream)

        with tempfile.TemporaryDirectory() as directory:
            profile = Path(directory) / "acr.openai.toml"
            profile.write_text(
                '[agent]\nbackend = "openai-agents"\n'
                '[openai]\nadapter = "chatgpt"\nwire_api = "responses"\nstream = true\n',
                encoding="utf-8",
            )
            with patch.dict(os.environ, {}, clear=True):
                cfg = load_config(profile)
            self.assertEqual(cfg.provider.adapter, "chatgpt")
            self.assertEqual(cfg.provider.adapter_source, "profile")
            self.assertIn("Using ChatGPT plan", format_billing_notice(cfg))
            self.assertIn(CHATGPT_USAGE_URL, format_billing_notice(cfg))
            self.assertNotIn("ACR_OPENAI_ADAPTER", format_billing_notice(cfg))

            with patch.dict(os.environ, {"ACR_OPENAI_WIRE_API": "chat_completions"}, clear=True):
                with self.assertRaisesRegex(ConfigError, "wire_api"):
                    load_config(profile)
            with patch.dict(os.environ, {"ACR_OPENAI_STREAM": "false"}, clear=True):
                with self.assertRaisesRegex(ConfigError, "stream"):
                    load_config(profile)
            with patch.dict(os.environ, {"ACR_OPENAI_ADAPTER": "openai"}, clear=True):
                reversed_cfg = load_config(profile)
            self.assertEqual(reversed_cfg.provider.adapter, "openai")
            self.assertEqual(reversed_cfg.provider.adapter_source, "env")
            notice = format_billing_notice(reversed_cfg)
            self.assertIn("OpenAI API key", notice)
            self.assertIn("ACR_OPENAI_ADAPTER", notice)

        with patch.dict(os.environ, {"ACR_OPENAI_ADAPTER": "chatgpt"}, clear=True):
            env_cfg = load_config()
        self.assertEqual(env_cfg.provider.adapter, "chatgpt")
        self.assertEqual(env_cfg.provider.adapter_source, "env")
        self.assertIn("ACR_OPENAI_ADAPTER", format_billing_notice(env_cfg))
        self.assertIn(CHATGPT_USAGE_URL, format_billing_notice(env_cfg))

    def test_chatgpt_adapter_ignores_legacy_key_url_and_rejects_custom_headers(self):
        config = RunConfig(
            wire_api="responses",
            stream=True,
            provider=ProviderConfig(adapter="chatgpt", adapter_source="env"),
        )
        env = {
            "ACR_API_KEY": "relay-key-ignored",
            "ACR_BASE_URL": "https://relay.invalid/v1",
            "OPENAI_API_KEY": "legacy-key-ignored",
            "OPENAI_BASE_URL": "https://legacy.invalid/v1",
            "OPENAI_ORG_ID": "org_ignored",
            "OPENAI_PROJECT_ID": "proj_ignored",
        }
        with patch.dict(os.environ, env, clear=True):
            backend = OpenAIAgentsBackend(config, chatgpt_session=MockSession())
            model, client = backend._build_model("custom-review-model")
            try:
                self.assertEqual(type(model).__name__, "OpenAIResponsesModel")
                self.assertEqual(str(client.base_url), "https://api.openai.com/v1/")
                self.assertEqual(client.max_retries, 0)
            finally:
                asyncio.run(client.close())

        with patch.dict(os.environ, {**env, "OPENAI_CUSTOM_HEADERS": '{"Authorization": "Bearer hijack"}'}, clear=True):
            with self.assertRaisesRegex(AbortRunError, "OPENAI_CUSTOM_HEADERS"):
                OpenAIAgentsBackend(config, chatgpt_session=MockSession())
        with patch.dict(os.environ, {**env, "OPENAI_AGENTS_DONT_LOG_MODEL_DATA": "false"}, clear=True):
            with self.assertRaisesRegex(AbortRunError, "OPENAI_AGENTS_DONT_LOG_MODEL_DATA"):
                OpenAIAgentsBackend(config, chatgpt_session=MockSession())

    def test_billing_notice_prints_once_to_stderr_before_first_request(self):
        config = RunConfig(
            review_model="custom-review",
            postprocess_model="custom-postprocess",
            provider=ProviderConfig(adapter="openai", api_key_env="ACR_TEST_API_KEY", adapter_source="env"),
        )
        with patch.dict(os.environ, {"ACR_TEST_API_KEY": "test-only"}, clear=True):
            backend = OpenAIAgentsBackend(config)
        err = io.StringIO()
        with redirect_stderr(err):
            backend._emit_billing_notice_once()
            backend._emit_billing_notice_once()
        lines = [line for line in err.getvalue().splitlines() if line.strip()]
        self.assertEqual(len(lines), 1)
        self.assertIn("Using OpenAI API key", lines[0])
        self.assertIn("ACR_OPENAI_ADAPTER", lines[0])
