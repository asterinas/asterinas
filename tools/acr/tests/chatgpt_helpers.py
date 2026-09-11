"""Offline fixtures for exercising ChatGPT requests through the real Agents SDK."""

import json
from unittest.mock import patch

import httpx

from acr.agents.openai_agents.chatgpt import build_chatgpt_client


def sse_bytes(events: list[dict]) -> bytes:
    chunks = []
    for event in events:
        event_type = event["type"]
        chunks.append(f"event: {event_type}\ndata: {json.dumps(event)}\n\n")
    return "".join(chunks).encode("utf-8")


class MockSession:
    def __init__(self, tokens: tuple[str, ...] = ("chatgpt-tok",)) -> None:
        self.tokens = list(tokens)
        self.calls = 0

    def check_ready(self) -> None:
        return None

    async def access_token(self) -> str:
        index = min(self.calls, len(self.tokens) - 1)
        self.calls += 1
        return self.tokens[index]


def mock_chatgpt_client(handler):
    """Keep SDK request building and streaming, replace only the HTTP transport."""
    def build(token_provider):
        client = httpx.AsyncClient(transport=httpx.MockTransport(handler), follow_redirects=False)
        return build_chatgpt_client(token_provider, http_client=client)

    return patch("acr.agents.openai_agents.backend.build_chatgpt_client", side_effect=build)
