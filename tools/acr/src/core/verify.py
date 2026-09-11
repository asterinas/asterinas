"""Verification agent plus deterministic verdict application."""

from __future__ import annotations

import hashlib
import json
from typing import Mapping

from ..agents.output_parser import parse_model
from ..agents.protocol import AgentBackend, AgentRequest
from ..agents.factories import AgentFactory
from ..agents.retry import run_with_retries
from ..config import RunConfig
from .contracts import ReviewComment, VerificationEnvelope
from .evidence import EvidenceIndex, Location, cited_rules, verification_sources
from .events import EventLogger
from .resolve import ResolvedTarget
from ..agents.tracing import logger_sink
from .assemble import RetractedFinding, ReviewDocument


class VerificationError(RuntimeError):
    code = "VERIFICATION_ERROR"


def comment_id(comment: ReviewComment, index: int) -> str:
    payload = json.dumps(comment.model_dump(exclude_none=True), sort_keys=True, ensure_ascii=False)
    return f"c{index + 1}-{hashlib.sha256(payload.encode()).hexdigest()[:12]}"


def _verification_input(
    ids: Mapping[str, ReviewComment], config: RunConfig, target: ResolvedTarget | None,
    evidence: Mapping[str | None, EvidenceIndex], digests: Mapping[str, str],
) -> str:
    comments = {cid: comment.model_dump(exclude_none=True) for cid, comment in ids.items()}
    content: dict[str, object] = {"comments": comments}
    allowed = config.tools.verification if config.tools_enabled else ()
    if target and allowed:
        read_source = "source.read" in allowed and (target.mode == "files" or "git.show" in allowed)
        related: list[Location] = []
        names: dict[str, set[str]] = {}
        for cid, comment in ids.items():
            index = evidence.get(comment.persona) or evidence.get(None)
            if index is None:
                continue
            if read_source and (sites := index.related(comment)):
                comments[cid]["related"] = [f"{path}:{line}" for path, line in sites]
                related.extend(sites)
            name = comment.grounding.strip("`")
            if "guideline.show" in allowed and (comment.persona, digests.get(comment.persona), name) in index.rules:
                names.setdefault(comment.persona, set()).add(name)
        sources = verification_sources(target, list(ids.values()), related) if read_source else {}
        if sources:
            content["source"] = sources
        if names and (rules := cited_rules(target.repo_root, names, digests)):
            content["rules"] = rules
    return json.dumps(content, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


async def verify_document(
    document: ReviewDocument, backend: AgentBackend, config: RunConfig, *,
    target: ResolvedTarget | None = None, logger: EventLogger | None = None,
    evidence: Mapping[str | None, EvidenceIndex] | None = None,
    catalog_digests: Mapping[str, str] | None = None,
) -> ReviewDocument:
    if not document.comments:
        return document
    ids = {comment_id(comment, index): comment for index, comment in enumerate(document.comments)}
    payload = _verification_input(ids, config, target, evidence or {}, catalog_digests or {})
    request = AgentRequest.from_invocation(AgentFactory(config).verification(payload, catalog_digests=catalog_digests))

    async def run_and_validate():
        response = await backend.run(request, event_sink=logger_sink(logger, stage="verification") if logger is not None else None)
        if logger is not None:
            logger.agent_artifact(stage="verification", agent_run_id=response.agent_run_id, value=response.raw_output or response.value)
        result = parse_model(response.value, VerificationEnvelope)
        by_id = {item.comment_id: item for item in result.items}
        if len(by_id) != len(result.items):
            raise VerificationError("verification returned duplicate comment IDs")
        missing = set(ids) - set(by_id)
        unknown = set(by_id) - set(ids)
        if missing or unknown:
            raise VerificationError(f"verification results must cover comments exactly; missing={sorted(missing)}, unknown={sorted(unknown)}")
        return by_id

    by_id = await run_with_retries(run_and_validate, config.retries)
    kept: list[ReviewComment] = []
    retracted = list(document.retracted)
    for index, comment in enumerate(document.comments):
        cid = comment_id(comment, index)
        item = by_id[cid]
        if item.verdict == "refuted":
            retracted.append(RetractedFinding(cid, comment, item.reason))
        elif item.verdict == "uncertain":
            if not comment.problem.startswith("(unverified) "):
                comment = comment.model_copy(update={"problem": "(unverified) " + comment.problem})
            kept.append(comment)
        else:
            kept.append(comment)
    verified = ReviewDocument(document.meta, kept, retracted, document.summary)
    return verified
