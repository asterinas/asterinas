# OpenAI Agents Backend

The `openai-agents` backend runs ACR's agents through the Python OpenAI Agents SDK.
ACR owns persona activation, scheduling, whole-agent retries, validation, and report generation.
The backend and its adapters live in [`src/agents/openai_agents/`](../src/agents/openai_agents/).

## What's in this directory

| Component | Role |
|---|---|
| [`agents/openai_agents/backend.py`](../src/agents/openai_agents/backend.py) | Creates the model client, SDK agent, Runner invocation, output schema, and request retry policy. |
| [`agents/openai_agents/chatgpt_auth.py`](../src/agents/openai_agents/chatgpt_auth.py) | Handles browser sign-in, identity checks, token renewal, and sign-out. |
| [`agents/openai_agents/chatgpt_store.py`](../src/agents/openai_agents/chatgpt_store.py) | Stores one ChatGPT session and coordinates updates across processes. |
| [`agents/openai_agents/chatgpt.py`](../src/agents/openai_agents/chatgpt.py) | Configures the ChatGPT client, tools, and error handling. |
| [`agents/openai_agents/protocol.py`](../src/agents/openai_agents/protocol.py) | Defines backend errors and adapts provider errors, final output, usage, and reasoning summaries. |
| [`agents/openai_agents/responses.py`](../src/agents/openai_agents/responses.py) | Removes unknown metadata from replayed Responses messages using the SDK's protocol schema. |
| [`agents/openai_agents/tracing.py`](../src/agents/openai_agents/tracing.py) | Routes SDK traces and spans to ACR's local event logger. |
| [`agents/openai_agents/tools.py`](../src/agents/openai_agents/tools.py) | Adapts repository tools into SDK `FunctionTool` callbacks. |
| [`tools/protocol.py`](../src/tools/protocol.py) | Defines the shared broker and enforces tool allowlists, timeouts, and output limits for all backends. |

## How to use this backend

Without `--config`, ACR uses [`acr.openai.toml`](../acr.openai.toml).
The reference profile selects `any-llm` for a relay.
Set `openai.adapter` in a copy of the profile or override it with `ACR_OPENAI_ADAPTER`.

### Sign in with ChatGPT

Sign in once in a local browser to use your ChatGPT plan without an API key.

```sh
tools/acr/run.sh auth login
tools/acr/run.sh auth status
```

If you signed in without plan access, run `tools/acr/run.sh auth login --enable-plan`.
See [ChatGPT authentication](interface.md#chatgpt-authentication) for all login options and sign-out.

Signing in leaves your profile unchanged.
To use your plan for one review, set `ACR_OPENAI_ADAPTER` for that command.

```sh
ACR_OPENAI_ADAPTER=chatgpt tools/acr/run.sh diff HEAD^ /tmp/review.md
```

For repeated use, update the `[openai]` table in your profile and pass it with `--config`.
The `chatgpt` adapter requires streaming over the Responses API.

```toml
[openai]
adapter = "chatgpt"
wire_api = "responses"
stream = true
```

ACR sends model requests to `https://api.openai.com/v1/responses`.
It ignores `ACR_API_KEY` and `ACR_BASE_URL` and rejects nonempty `OPENAI_CUSTOM_HEADERS`
so relay settings cannot override the destination or authorization header.

### Use an API key

For a relay, use the model IDs it expects (for example, `provider/model-id`)
and export the key and endpoint.

```sh
export ACR_API_KEY='<your-api-key>'
export ACR_BASE_URL='<your-base-url>'
tools/acr/run.sh diff origin/main /tmp/review.md
```

For the official OpenAI API, set `ACR_API_KEY`, leave `ACR_BASE_URL` unset,
and use a profile like this one.

```toml
[agent.persona_review]
model = "gpt-5.5"

[agent.postprocess]
model = "gpt-5.5"

[openai]
adapter = "openai"
```

See [Configuration](interface.md#configuration) for every setting.

## ChatGPT session lifecycle

Browser sign-in uses OAuth with PKCE and a temporary callback on `127.0.0.1`.
ACR verifies the ID token before saving the session in `~/.config/acr/chatgpt.json` (mode `0600`).
If `XDG_CONFIG_HOME` is absolute, ACR uses `$XDG_CONFIG_HOME/acr/chatgpt.json`.
Signing out preserves the client registration and verified account ID for the next login.

All agents in one backend share a `ChatGPTSession`.
The session checks for plan access (`chatgpt.tokens.use.direct`) and renews the access token as needed before each model request, including requests after tool calls.
Concurrent agents share one refresh task.
A file lock prevents two processes from refreshing the same token.
If ACR cannot tell whether the server replaced a refresh token,
it asks you to sign in again to avoid reusing that token.

## One fresh SDK agent per call

Each `AgentBackend.run()` creates a fresh SDK `Agent`, model client, and Runner invocation.
The Runner handles model responses and tool calls until it gets the stage's final output.
By default, ACR consumes events from `Runner.run_streamed()` without printing partial output.
With `openai` or `any-llm`, set `openai.stream = false` to use `Runner.run()`.

For fanout mode, ACR passes no conversation history or SDK session between personas.
One persona's transcript therefore doesn't become another persona's context.
Combined mode receives one invocation containing all active persona blocks.

## Instructions and input

See [Agent instructions](execution_model.md#agent-instructions)
for the shared instruction contents and stage-specific prompts.

The backend supplies the instructions as `Agent.instructions`
and passes task input separately to the Runner.

## Tools and the write boundary

[`agents/openai_agents/tools.py`](../src/agents/openai_agents/tools.py)
converts the role-scoped broker's definitions into SDK `FunctionTool` objects for `Agent.tools`.
Their Python callbacks execute through the shared `ToolBroker`, without an MCP transport.
The broker enforces allowlists, timeouts, and output limits;
the default repository tools are read-only.

## Logs and cost

Before its first request, the backend prints the selected adapter and billing source to stderr.
Agent and broker events, final output, returned reasoning summaries, and token usage
use the common [run records](execution_model.md#run-records).
In ChatGPT mode, SDK spans omit sensitive inputs and responses.
The local run directory still contains the review input and report.

With `chatgpt`, HTTP 401 stops the run and leaves the saved credentials intact.
ACR can retry an ordinary HTTP 429.
If an HTTP response or stream event reports `subscription_sharing_usage_limit_exceeded`,
ACR stops the run without retrying or switching to an API key.
Check [ChatGPT usage](https://chatgpt.com/settings/usage) before trying again.
