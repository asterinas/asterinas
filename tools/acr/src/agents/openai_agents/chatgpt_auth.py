"""Sign in with ChatGPT and renew the single local session on demand."""

from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import http.server
import secrets
import sys
import threading
import time
import urllib.parse
import webbrowser
from collections.abc import Callable
from dataclasses import dataclass
from datetime import datetime

import httpx
import jwt
from pydantic import BaseModel, ConfigDict, Field

from ..protocol import AbortRunError
from .chatgpt import CHATGPT_API_BASE_URL, CHATGPT_USAGE_URL
from .chatgpt_store import PLAN_USAGE_SCOPE, ChatGPTAuthRecord, ChatGPTCredentialStore, ChatGPTStoreError


AUTH_ISSUER = "https://auth.openai.com"
DISCOVERY_URL = f"{AUTH_ISSUER}/.well-known/openid-configuration"
AUTHORIZE_ENDPOINT = f"{AUTH_ISSUER}/api/accounts/authorize"
TOKEN_ENDPOINT = f"{AUTH_ISSUER}/api/accounts/oauth/token"
DYNAMIC_CLIENT_ID = "dynamic_agent_client"
REQUESTED_SCOPES = f"openid profile email offline_access resource.invoke {PLAN_USAGE_SCOPE}"
REFRESH_WINDOW_SECONDS = 300
LOGIN_COMMAND = "tools/acr/run.sh auth login"
INVALID_REFRESH_CODES = {
    "invalid_grant", "invalid_refresh_token", "token_expired", "refresh_token_expired",
    "refresh_token_invalidated", "refresh_token_reused",
}


class ChatGPTAuthError(AbortRunError):
    """A terminal authentication failure, safe to report without HTTP payloads."""


class _InvalidIdentityError(ChatGPTAuthError):
    """A definitive identity validation failure after rotating credentials."""


class _TokenResponse(BaseModel):
    model_config = ConfigDict(strict=True, str_min_length=1, allow_inf_nan=False)

    access_token: str = Field(repr=False)
    refresh_token: str = Field(repr=False)
    id_token: str | None = Field(default=None, repr=False)
    token_type: str
    expires_in: int = Field(gt=0, le=86_400)
    scope: str | None = None
    earliest_refresh_at: int | str | None = None


def _apply_tokens(record: ChatGPTAuthRecord, response: httpx.Response, *, login: bool) -> ChatGPTAuthRecord:
    try:
        tokens = _TokenResponse.model_validate_json(response.content)
        if tokens.token_type.lower() != "bearer" or (login and (not tokens.id_token or tokens.scope is None)):
            raise ValueError
        expires = time.time() + tokens.expires_in
        earliest = tokens.earliest_refresh_at or 0
        if isinstance(earliest, str):
            timestamp = datetime.fromisoformat(earliest)
            if timestamp.tzinfo is None:
                raise ValueError
            earliest = timestamp.timestamp()
        if not 0 <= earliest <= expires:
            raise ValueError
    except (ValueError, OverflowError):
        raise ChatGPTAuthError(f"Invalid OpenAI token response. Run {LOGIN_COMMAND} again.") from None

    return record.model_copy(update={
        "access_token": tokens.access_token,
        "refresh_token": tokens.refresh_token,
        "id_token": tokens.id_token or record.id_token,
        "scope": tuple(tokens.scope.split()) if tokens.scope is not None else record.scope,
        "expires_at": expires,
        "earliest_refresh_at": earliest,
        "refresh_uncertain": False,
        "pending_validation": bool(tokens.id_token),
    })


def _discovered_endpoint(client: httpx.Client, field: str) -> str:
    """Only trust endpoints on the same HTTPS origin as the fixed issuer."""
    try:
        response = client.get(DISCOVERY_URL)
        if response.status_code != 200:
            raise ValueError
        discovery = response.json()
        if discovery["issuer"] != AUTH_ISSUER:
            raise ValueError
        url = discovery[field]
        parts = urllib.parse.urlsplit(url)
        if (parts.scheme, parts.netloc) != ("https", "auth.openai.com") or parts.fragment or parts.query:
            raise ValueError
        return url
    except (KeyError, ValueError, TypeError, AttributeError):
        raise ChatGPTAuthError("Invalid OpenAI identity provider metadata.") from None


def _validate_identity(client: httpx.Client, record: ChatGPTAuthRecord, *, login: bool) -> ChatGPTAuthRecord:
    """Validate the signed identity before using any newly issued credentials."""
    if not record.id_token or len(record.id_token) > 1 << 20:
        raise _InvalidIdentityError("ChatGPT identity verification failed. Run tools/acr/run.sh auth login again.")
    jwks = client.get(_discovered_endpoint(client, "jwks_uri"))
    if jwks.status_code != 200:
        raise ChatGPTAuthError("Unable to verify the ChatGPT identity. Retry sign-in later.")
    try:
        header = jwt.get_unverified_header(record.id_token)
        keys = jwt.PyJWKSet.from_dict(jwks.json())
        key = keys[header["kid"]]
        if (
            not isinstance(header.get("kid"), str)
            or header["kid"] != key.key_id
            or header.get("crit")
            or key.public_key_use not in (None, "sig")
            or key.algorithm_name != "RS256"
            or key.key.key_size < 2048
        ):
            raise ValueError
        claims = jwt.decode(
            record.id_token, key.key, algorithms=["RS256"], audience=record.client_id,
            issuer=AUTH_ISSUER, options={"require": ["sub", "exp", "iss", "aud", "iat"]},
        )
        multi_audience = isinstance(claims["aud"], list) and len(claims["aud"]) > 1
        if ("azp" in claims or multi_audience) and claims.get("azp") != record.client_id:
            raise ValueError
        subject = claims["sub"]
        if not isinstance(subject, str) or not subject or (record.subject and subject != record.subject):
            raise ValueError
        if (login or "nonce" in claims) and (not record.nonce or claims.get("nonce") != record.nonce):
            raise ValueError
    except (jwt.PyJWTError, KeyError, ValueError, TypeError, AttributeError):
        raise _InvalidIdentityError("ChatGPT identity verification failed. Run tools/acr/run.sh auth login again.") from None
    return record.model_copy(update={"subject": subject, "pending_validation": False})


@dataclass(frozen=True)
class _CallbackResult:
    code: str
    client_id: str | None


class _LocalAuthServer(http.server.ThreadingHTTPServer):
    """One browser sign-in. Never log the launch URL or callback parameters."""

    allow_reuse_address = False

    def __init__(self, state: str):
        super().__init__(("127.0.0.1", 0), _CallbackHandler)
        self.state = state
        self.origin = f"http://127.0.0.1:{self.server_port}"
        self.redirect_uri = self.origin + "/auth/callback"
        self.start_path = f"/auth/start/{secrets.token_urlsafe(24)}"
        self.authorize_url = ""
        self.lock = threading.Lock()
        self.done = threading.Event()
        self.result: _CallbackResult | None = None

    def authorize(self, open_url: Callable[[str], None], timeout: float = 300) -> _CallbackResult:
        thread = threading.Thread(target=self.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            open_url(self.origin + self.start_path)
            if not self.done.wait(timeout):
                raise ChatGPTAuthError("Timed out waiting for ChatGPT sign-in.")
            if not self.result:
                raise ChatGPTAuthError("ChatGPT sign-in was cancelled or denied.")
            return self.result
        finally:
            self.shutdown()
            thread.join()


class _CallbackHandler(http.server.BaseHTTPRequestHandler):
    server: _LocalAuthServer

    def log_message(self, *_args: Any) -> None:
        pass

    def do_GET(self) -> None:
        server = self.server
        if self.client_address[0] != "127.0.0.1" or self.headers.get("Host") != f"127.0.0.1:{server.server_port}":
            self.send_error(403)
            return
        path, _, query = self.path.partition("?")
        with server.lock:
            if path == server.start_path and server.authorize_url:
                self.send_response(302)
                self.send_header("Location", server.authorize_url)
                server.authorize_url = ""
            elif path == "/auth/callback" and not server.done.is_set():
                params = urllib.parse.parse_qs(query, keep_blank_values=True)
                if any(len(v) != 1 for v in params.values()) or params.get("state") != [server.state]:
                    self.send_error(400)
                    return
                code = params.get("code", [""])[0]
                denied = "error" in params
                if (denied and "code" in params) or (not denied and not code):
                    self.send_error(400)
                    return
                if code:
                    server.result = _CallbackResult(code, params.get("client_id", [None])[0])
                server.done.set()
                self.send_response(200 if server.result else 400)
            else:
                self.send_error(404)
                return
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        self.end_headers()
        self.wfile.write(b"Return to Aster Code Review to check the sign-in result.")


def build_authorize_url(
    server: _LocalAuthServer, record: ChatGPTAuthRecord, nonce: str, verifier: str, enable_plan: bool,
) -> str:
    """Register once, then use the issued client ID on subsequent logins."""
    digest = hashlib.sha256(verifier.encode("ascii")).digest()
    params = {
        "response_type": "code",
        "redirect_uri": server.redirect_uri,
        "scope": REQUESTED_SCOPES,
        "state": server.state,
        "nonce": nonce,
        "code_challenge": base64.urlsafe_b64encode(digest).rstrip(b"=").decode("ascii"),
        "code_challenge_method": "S256",
        "resource": CHATGPT_API_BASE_URL,
        "ext_agent_host_id": record.ext_agent_host_id,
        "client_id": record.client_id or DYNAMIC_CLIENT_ID,
    }
    if not record.client_id:
        params["agent_name_hint"] = "Aster Code Review"
    elif record.id_token:
        params["id_token_hint"] = record.id_token
    if enable_plan:
        params["prompt"] = "consent"
    return f"{AUTHORIZE_ENDPOINT}?{urllib.parse.urlencode(params)}"


def login(
    store: ChatGPTCredentialStore, *, enable_plan: bool, open_url: Callable[[str], None],
) -> ChatGPTAuthRecord:
    with store.locked():
        existing = store.load()
        if not store.path.exists():
            store.save(existing)
    nonce, verifier = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
    with _LocalAuthServer(secrets.token_urlsafe(32)) as server:
        server.authorize_url = build_authorize_url(server, existing, nonce, verifier, enable_plan)
        callback = server.authorize(open_url)
    client_id = callback.client_id if callback.client_id is not None else existing.client_id
    if not client_id or client_id == DYNAMIC_CLIENT_ID or (existing.client_id and client_id != existing.client_id):
        raise ChatGPTAuthError("Missing or mismatched issued ChatGPT client ID.")

    with httpx.Client(timeout=30, trust_env=False, follow_redirects=False) as client:
        response = client.post(TOKEN_ENDPOINT, data={
            "grant_type": "authorization_code",
            "code": callback.code,
            "redirect_uri": server.redirect_uri,
            "client_id": client_id,
            "code_verifier": verifier,
            "resource": CHATGPT_API_BASE_URL,
        })
        if response.status_code != 200:
            raise ChatGPTAuthError(f"ChatGPT sign-in failed during token exchange (HTTP {response.status_code}).")
        issued = existing.model_copy(update={"client_id": client_id, "nonce": nonce})
        record = _validate_identity(client, _apply_tokens(issued, response, login=True), login=True)
        record = record.model_copy(update={"reauth_required": False})

    # Do not overwrite a login or logout that raced the browser round trip.
    with store.locked():
        if store.load() != existing:
            raise ChatGPTAuthError("ChatGPT credentials changed during sign-in. Please retry.")
        store.save(record)
    return record


def logout(store: ChatGPTCredentialStore) -> bool:
    """Clear local tokens even if the remote revocation cannot be confirmed."""
    with store.locked():
        record = store.load()
        if not record.is_logged_in:
            return True
        store.save(record.clear_session())
    if not record.refresh_token:
        return True
    with httpx.Client(timeout=10, trust_env=False, follow_redirects=False) as client:
        for attempt in range(3):
            try:
                endpoint = _discovered_endpoint(client, "revocation_endpoint")
                client.post(endpoint, data={
                    "token": record.refresh_token, "token_type_hint": "refresh_token", "client_id": record.client_id,
                }).raise_for_status()
                return True
            except ChatGPTAuthError:
                return False
            except httpx.HTTPStatusError as exc:
                if exc.response.status_code < 500:
                    return False
            except httpx.RequestError:
                pass
            if attempt < 2:
                time.sleep(0.25 * 2**attempt)
    return False


def _refresh(client: httpx.Client, store: ChatGPTCredentialStore, record: ChatGPTAuthRecord) -> ChatGPTAuthRecord:
    if not record.refresh_token:
        raise ChatGPTAuthError(f"ChatGPT login expired. Run {LOGIN_COMMAND}.")

    # An interruption after the request leaves the client may have consumed the old
    # refresh token. Only clear this marker on a definite result.
    store.save(record.model_copy(update={"refresh_uncertain": True}))
    for attempt in range(4):
        try:
            response = client.post(TOKEN_ENDPOINT, data={
                "grant_type": "refresh_token", "refresh_token": record.refresh_token,
                "client_id": record.client_id, "resource": CHATGPT_API_BASE_URL,
            })
            break
        except (httpx.ConnectError, httpx.ConnectTimeout):
            if attempt == 3:
                store.save(record)
                raise ChatGPTAuthError("Cannot connect to OpenAI to refresh ChatGPT. Please retry.") from None
            time.sleep(2 ** attempt)
        except httpx.HTTPError:
            raise ChatGPTAuthError(f"ChatGPT refresh outcome unknown. Run {LOGIN_COMMAND} again.") from None

    if response.status_code != 200:
        try:
            code = response.json()["error"]
            if isinstance(code, dict):
                code = code.get("code")
        except (KeyError, TypeError, ValueError):
            code = None
        if isinstance(code, str) and code in INVALID_REFRESH_CODES:
            store.save(record.clear_session())
            raise ChatGPTAuthError(f"ChatGPT authorization expired or was revoked. Run {LOGIN_COMMAND}.")
        if response.status_code in {408, 500, 502, 503, 504}:
            raise ChatGPTAuthError(
                "OpenAI may have rotated the ChatGPT token before the refresh failed. "
                f"Run {LOGIN_COMMAND} again."
            )
        store.save(record)
        raise ChatGPTAuthError(f"OpenAI rejected token refresh (HTTP {response.status_code}). Check your login.")

    updated = _apply_tokens(record, response, login=False)
    # Persist rotated credentials before fetching JWKS. A transient failure there
    # must retry validation, never resubmit a consumed refresh token.
    store.save(updated)
    return updated


class ChatGPTSession:
    """One singleflight refresh task per backend, one locked rotation across processes."""

    def __init__(self, store: ChatGPTCredentialStore | None = None) -> None:
        self.store = store or ChatGPTCredentialStore()
        self._refresh_task: asyncio.Task[str] | None = None

    def check_ready(self) -> ChatGPTAuthRecord:
        try:
            record = self.store.load()
        except ChatGPTStoreError as exc:
            raise ChatGPTAuthError(str(exc)) from None
        if not record.is_logged_in:
            raise ChatGPTAuthError(f"Not signed in to ChatGPT. Run {LOGIN_COMMAND}.")
        if record.reauth_required:
            raise ChatGPTAuthError(f"ChatGPT requires fresh authorization. Run {LOGIN_COMMAND}.")
        if not record.has_plan_scope and not record.pending_validation:
            raise ChatGPTAuthError(f"ChatGPT plan access is not authorized. Run {LOGIN_COMMAND} --enable-plan.")
        return record

    @staticmethod
    def _needs_refresh(record: ChatGPTAuthRecord) -> bool:
        now = time.time()
        return now >= record.expires_at or (
            now >= record.expires_at - REFRESH_WINDOW_SECONDS and now >= record.earliest_refresh_at
        )

    async def access_token(self) -> str:
        """Called by AsyncOpenAI before each request, including tool round trips."""
        # No await between checking and publishing the task. A cancelled waiter
        # must not cancel token rotation for the other personas.
        task = self._refresh_task
        if task is None or task.done():
            record = self.check_ready()
            if not record.refresh_uncertain and not record.pending_validation and not self._needs_refresh(record):
                assert record.access_token is not None
                return record.access_token
            task = asyncio.create_task(asyncio.to_thread(self._refresh_locked))
            self._refresh_task = task
            task.add_done_callback(self._on_refresh_done)
        return await asyncio.shield(task)

    def _on_refresh_done(self, task: asyncio.Task[str]) -> None:
        if self._refresh_task is task:
            self._refresh_task = None
        if not task.cancelled():
            task.exception()  # All waiters may already have been cancelled.

    def _refresh_locked(self) -> str:
        try:
            with self.store.locked(), httpx.Client(timeout=15, trust_env=False, follow_redirects=False) as client:
                record = self.check_ready()
                # Only the lock holder can distinguish an interrupted rotation from
                # an in-flight refresh in a different process.
                if record.refresh_uncertain:
                    raise ChatGPTAuthError(f"ChatGPT refresh outcome unknown. Run {LOGIN_COMMAND} again.")
                if not record.pending_validation and self._needs_refresh(record):
                    record = _refresh(client, self.store, record)
                if record.pending_validation:
                    try:
                        record = _validate_identity(client, record, login=False)
                    except _InvalidIdentityError:
                        self.store.save(record.model_copy(update={"pending_validation": False, "reauth_required": True}))
                        raise
                    self.store.save(record)
                if not record.has_plan_scope:
                    raise ChatGPTAuthError(f"ChatGPT plan access was removed. Run {LOGIN_COMMAND} --enable-plan.")
                if record.expires_at <= time.time():
                    raise ChatGPTAuthError(f"ChatGPT login expired. Run {LOGIN_COMMAND}.")
                assert record.access_token is not None
                return record.access_token
        except httpx.HTTPError:
            raise ChatGPTAuthError("Unable to validate the renewed ChatGPT identity. Retry later.") from None
        except (OSError, ChatGPTStoreError):
            raise ChatGPTAuthError("Cannot update ChatGPT credentials. Check your private configuration directory.") from None


def auth_main(argv: list[str]) -> int:
    """Manage the local ChatGPT login without loading a review profile."""
    parser = argparse.ArgumentParser(prog="acr auth")
    commands = parser.add_subparsers(dest="command", required=True)
    login_parser = commands.add_parser("login", help="Sign in with ChatGPT")
    login_parser.add_argument("--enable-plan", action="store_true", help="Request ChatGPT plan access again")
    login_parser.add_argument("--no-browser", action="store_true", help="Show a one-time local sign-in link")
    commands.add_parser("status", help="Show the local sign-in and ChatGPT plan status")
    commands.add_parser("logout", help="Revoke and clear session tokens")
    args = parser.parse_args(argv)
    store = ChatGPTCredentialStore()

    def launch(url: str) -> None:
        if args.no_browser or not webbrowser.open(url):
            print(f"Open this one-time link in a local browser: {url}", flush=True)

    try:
        if args.command == "logout":
            if not logout(store):
                print("Remote revocation unconfirmed. Disconnect ACR in ChatGPT settings.", file=sys.stderr)
            print("Signed out. Local ChatGPT session tokens cleared.")
            return 0
        if args.command == "login":
            print("Continue with ChatGPT. Eligible requests count toward your ChatGPT plan.", flush=True)
            record = login(store, enable_plan=args.enable_plan, open_url=launch)
        else:
            record = store.load()
        if not record.is_logged_in:
            print("Status: signed out")
            return 0
        if record.refresh_uncertain:
            print("ChatGPT token refresh in progress or interrupted. Check again before signing in.")
        elif record.reauth_required:
            print(f"ChatGPT identity needs renewed authorization. Run {LOGIN_COMMAND}.")
        elif record.pending_validation:
            print("ChatGPT identity verification pending. ACR will retry before the next request.")
        elif not record.has_plan_scope:
            print(f"Signed in without ChatGPT plan access. Run {LOGIN_COMMAND} --enable-plan.")
        else:
            print("Signed in with ChatGPT. Plan access authorized.")
        if ChatGPTSession._needs_refresh(record):
            print("Token renewal due on next request.")
        print(f"Manage usage: {CHATGPT_USAGE_URL}")
        return 0
    except (ChatGPTAuthError, ChatGPTStoreError) as exc:
        print(f"acr auth: {exc}", file=sys.stderr)
    except (httpx.HTTPError, OSError):
        print("acr auth: Cannot complete ChatGPT authorization. Check network and file permissions.", file=sys.stderr)
    except KeyboardInterrupt:
        print("acr auth: Sign-in cancelled.", file=sys.stderr)
    except webbrowser.Error:
        print("acr auth: Cannot open a browser. Retry with --no-browser.", file=sys.stderr)
    except (TypeError, ValueError):
        print("acr auth: The local ChatGPT credentials are invalid. Check the private credential file.", file=sys.stderr)
    return 2
