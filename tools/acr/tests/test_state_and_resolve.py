from __future__ import annotations

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from acr.agents.fake import FakeBackend
from acr.agents.protocol import AgentEvent
from acr.config import RunConfig
from acr.core.activation import DeterministicActivationPolicy
from acr.core.contracts import ReviewComment
from acr.core.evidence import MAX_BLOB_BYTES, MAX_FILE_LINES, MAX_SOURCE_BYTES, MAX_SOURCE_LINES, verification_sources
from acr.core.orchestrator import run_review_sync
from acr.core.resolve import ResolveError, resolve_target
from acr.core.state import RunContext, Stage, load_state


class ResolveTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.git("init", "-q")
        self.git("commit", "--allow-empty", "-qm", "Base snapshot")

    def git(self, *args: str) -> None:
        subprocess.run(
            ["git", "-c", "user.name=ACR Test", "-c", "user.email=acr@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *args],
            cwd=self.root, capture_output=True, check=True,
        )

    def finding(self, name: str, line: int) -> ReviewComment:
        return ReviewComment(
            file=name, line=line, persona="maintainability", grounding="consistency",
            severity="minor", problem="inconsistent", fix="align",
        )

    def test_evidence_uses_the_reviewed_commit_and_ignores_invalid_sites(self):
        source = self.root / "source file.rs"
        source.write_text("fn original() {}\n", encoding="utf-8")
        (self.root / "alias.rs").symlink_to(source)
        (self.root / "binary").write_bytes(b"\xff\x00")
        (self.root / "large").write_bytes(b"file\n" + b" " * MAX_BLOB_BYTES)
        (self.root / "binary-nul").write_bytes(b"file\x00\n")
        self.git("add", "--", "source file.rs", "alias.rs", "binary", "binary-nul", "large")
        self.git("commit", "-qm", "Add sources")
        target = resolve_target("diff HEAD^ out.md", repo_root=self.root)
        source.write_text("fn replaced() {}\n", encoding="utf-8")
        self.git("commit", "-qam", "Change the file")
        sites = [self.finding(name, 1) for name in (
            "alias.rs", "binary", "binary-nul", "large", "../outside", ".git/config", "missing", ":(glob)*",
        )]
        self.assertEqual(verification_sources(target, sites + [self.finding(source.name, 2)]), {})
        self.assertEqual(
            verification_sources(target, sites + [self.finding(source.name, 1)]),
            {source.name: "1: fn original() {}"},
        )

    def test_files_evidence_respects_reviewed_ranges_and_deduplicates_lines(self):
        source = self.root / "foo.rs"
        source.write_text("outside\none\ntwo\nthree\noutside\n", encoding="utf-8")
        target = resolve_target("files foo.rs:2-4 out.md", repo_root=self.root)
        source.write_text("changed\n" * 5, encoding="utf-8")
        findings = [self.finding(source.name, number) for number in (2, 4, 2)]
        self.assertEqual(verification_sources(target, findings), {"foo.rs": "2: one\n3: two\n4: three"})

    def test_evidence_is_bounded_by_lines_and_encoded_bytes(self):
        names = ["alpha", "beta", "gamma"]
        for name in names:
            (self.root / name).write_text("字" * MAX_SOURCE_BYTES + "\n" + "line\n" * 300, encoding="utf-8")
        target = resolve_target("files alpha beta gamma out.md", repo_root=self.root)
        findings = [self.finding(name, line) for line in range(1, 260, 24) for name in names]
        sources = verification_sources(target, findings)
        self.assertEqual(set(sources), set(names))
        self.assertTrue(all(len(value.splitlines()) <= MAX_FILE_LINES for value in sources.values()))
        self.assertLessEqual(sum(len(value.splitlines()) for value in sources.values()), MAX_SOURCE_LINES)
        self.assertLessEqual(len(json.dumps(sources, ensure_ascii=False).encode()), MAX_SOURCE_BYTES)

    def test_source_windows_prioritize_primary_positions_over_extra_sites(self):
        (self.root / "foo.rs").write_text("code\n" * 1000, encoding="utf-8")
        target = resolve_target("files foo.rs out.md", repo_root=self.root)
        extra = [("foo.rs", line) for line in range(10, 900, 20)]
        sources = verification_sources(target, [self.finding("foo.rs", 950)], extra)
        self.assertIn("950: code", sources["foo.rs"])
        self.assertNotIn("890: code", sources["foo.rs"])
        self.assertLessEqual(len(sources["foo.rs"].splitlines()), MAX_FILE_LINES)

    def test_review_carries_callers_to_verification_only(self):
        (self.root / "lib.rs").write_text("fn example() {}\n", encoding="utf-8")
        (self.root / "caller.rs").write_text("fn caller() { example() }\n", encoding="utf-8")
        self.git("add", "--", "lib.rs", "caller.rs")
        self.git("commit", "-qm", "Add a caller")
        (self.root / "caller.rs").write_text("not part of the review\n", encoding="utf-8")
        finding = self.finding("lib.rs", 1).model_dump()
        finding["problem"] = "Inconsistent `example` calls"

        class CallingBackend(FakeBackend):
            async def run(self, request, *, event_sink=None, cancellation=None):
                if request.role == "persona":
                    event_sink(AgentEvent(
                        "tool.completed", "review", "persona", tool_name="source.search",
                        data={"ok": True, "output": "caller.rs:1:fn caller() { example() }\n../outside:1:example()"},
                    ))
                return await super().run(request, event_sink=event_sink, cancellation=cancellation)

        backend = CallingBackend({"maintainability": [finding]})
        policy = Mock()
        policy.for_paths.return_value = ("maintainability",)
        config = RunConfig(backend="fake", log_root=self.root / "logs", per_persona_context="yes")
        with patch("acr.core.prompts._guideline_catalog", return_value="GUIDELINE_CATALOG persona=maintainability digest=test"):
            output = run_review_sync("diff HEAD^ out.md", config, backend=backend, activation=policy, repo_root=self.root)
        inputs = {request.role: request.input_text for request in backend.requests}
        payload = json.loads(inputs["verification"])
        self.assertEqual(payload["source"]["caller.rs"], "1: fn caller() { example() }")
        self.assertNotIn("../outside", inputs["verification"])
        for published in (inputs["consolidation"], inputs["summary"], output.read_text()):
            self.assertNotIn("caller.rs", published)
            self.assertNotIn("related", published)

    def test_diff_activates_specialists_for_reverted_changes(self):
        paths = ("a guide.md", "boot.S")
        for path in paths:
            (self.root / path).write_text("added\n", encoding="utf-8")
        self.git("add", "--", *paths)
        self.git("commit", "-qm", "Add guide and assembly")
        self.git("revert", "--no-edit", "HEAD")
        self.git("commit", "--allow-empty", "-qm", "Commit message only")

        target = resolve_target("diff HEAD~3 out.md", repo_root=self.root)
        self.assertCountEqual(target.reviewed_paths, paths)
        self.assertEqual(
            DeterministicActivationPolicy().for_paths(target.reviewed_paths),
            ("maintainability", "development", "security", "hardware", "documentation"),
        )

    def test_diff_rejects_ranges_without_file_changes(self):
        with self.assertRaisesRegex(ResolveError, "no commits"):
            resolve_target("diff HEAD out.md", repo_root=self.root)

        self.git("commit", "--allow-empty", "-qm", "Commit message only")
        with self.assertRaisesRegex(ResolveError, "no file changes in the selected commits"):
            resolve_target("diff HEAD^ out.md", repo_root=self.root)


class StateTests(unittest.TestCase):
    def test_run_context_has_private_artifacts_and_resume_state(self):
        with tempfile.TemporaryDirectory() as temp:
            config = RunConfig(backend="fake", log_root=Path(temp))
            context = RunContext.create("files foo.rs out.md", config, run_id="acr-test")
            record = context.state.begin(Stage.RESOLVED)
            path = context.write_text("artifacts/example.txt", "hello")
            context.state.complete(record, artifact=path)
            context.save()
            self.assertEqual(load_state(context.root).stage, Stage.RESOLVED)
            resumed = RunContext.resume(context.root)
            self.assertEqual(resumed.state.run_id, "acr-test")
            self.assertNotIn("disclosure", resumed.manifest)
            self.assertEqual((context.root.stat().st_mode & 0o777), 0o700)
            self.assertEqual((path.stat().st_mode & 0o777), 0o600)
            self.assertTrue((context.root / "manifest.json").exists())


if __name__ == "__main__":
    unittest.main()
