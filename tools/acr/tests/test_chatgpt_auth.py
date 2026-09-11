from __future__ import annotations

import asyncio
import base64
import hashlib
import os
import stat
import multiprocessing
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse
import urllib.error
import urllib.request
from pathlib import Path
from unittest.mock import patch

import httpx
import jwt
from cryptography.hazmat.primitives.asymmetric import rsa

from acr.agents.openai_agents.chatgpt import CHATGPT_USAGE_URL
from acr.agents.openai_agents.chatgpt_auth import (
    AUTH_ISSUER,
    DYNAMIC_CLIENT_ID,
    ChatGPTAuthError,
    ChatGPTSession,
    login,
    logout,
)
from acr.agents.openai_agents.chatgpt_store import (
    PLAN_USAGE_SCOPE,
    ChatGPTAuthRecord,
    ChatGPTCredentialStore,
    ChatGPTStoreError,
)


def _generate_rsa_jwk(kid: str = "test-key-1") -> tuple[rsa.RSAPrivateKey, dict]:
    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk = jwt.algorithms.RSAAlgorithm.to_jwk(private_key.public_key(), as_dict=True)
    jwk["kid"] = kid
    jwk["use"] = "sig"
    jwk["alg"] = "RS256"
    return private_key, jwk


def _sign_id_token(
    private_key: rsa.RSAPrivateKey,
    *,
    kid: str = "test-key-1",
    sub: str = "user-123",
    aud: str = "client-issued-1",
    iss: str = AUTH_ISSUER,
    nonce: str | None = "nonce-1",
    email: str | None = "dev@example.invalid",
    exp_offset: int = 3600,
) -> str:
    now = int(time.time())
    claims: dict = {"sub": sub, "aud": aud, "iss": iss, "iat": now, "exp": now + exp_offset}
    if nonce is not None:
        claims["nonce"] = nonce
    if email is not None:
        claims["email"] = email
    return jwt.encode(claims, private_key, algorithm="RS256", headers={"kid": kid})


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def _http_get_no_redirect(url: str) -> tuple[int, dict[str, str], str]:
    opener = urllib.request.build_opener(_NoRedirect())
    try:
        with opener.open(url, timeout=5) as resp:
            return resp.status, dict(resp.headers.items()), resp.read().decode("utf-8")
    except urllib.error.HTTPError as exc:
        with exc:
            return exc.code, dict(exc.headers.items()), exc.read().decode("utf-8")


class ChatGPTAuthTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.store = ChatGPTCredentialStore(self.root / "cfg" / "acr" / "chatgpt.json")
        self.private_key, self.jwk = _generate_rsa_jwk()
        self.jwks = {"keys": [self.jwk]}
        self.discovery_doc = {
            "issuer": AUTH_ISSUER,
            "jwks_uri": "https://auth.openai.com/.well-known/jwks.json",
            "revocation_endpoint": "https://auth.openai.com/oauth/revoke",
        }

        self.params = {}
        self.tokens = {
            "token_type": "Bearer", "access_token": "access", "refresh_token": "refresh",
            "scope": f"openid {PLAN_USAGE_SCOPE}", "expires_in": 3600,
        }
        self.requests = []
        self.grant = {}
        client = httpx.Client

        def factory(**kwargs):
            return client(transport=httpx.MockTransport(self.respond), **kwargs)

        mock = patch("httpx.Client", side_effect=factory)
        mock.start()
        self.addCleanup(mock.stop)

    def respond(self, request):
        if request.url.path == "/.well-known/openid-configuration":
            return httpx.Response(200, json=self.discovery_doc)
        if request.url.path == "/.well-known/jwks.json":
            return httpx.Response(200, json=self.jwks)
        form = dict(urllib.parse.parse_qsl(request.content.decode()))
        self.requests.append(form)
        if request.url.path == "/oauth/revoke":
            return httpx.Response(200)
        self.assertEqual(request.url.path, "/api/accounts/oauth/token")
        self.assertEqual(form["resource"], "https://api.openai.com/v1")
        tokens = self.tokens.copy()
        if form["grant_type"] == "authorization_code":
            claims = {"nonce": self.params["nonce"], **self.grant}
            tokens["id_token"] = _sign_id_token(self.private_key, **claims)
        return httpx.Response(200, json=tokens)

    def browser(self, link):
        status, headers, _ = _http_get_no_redirect(link)
        self.assertEqual(status, 302)
        self.assertEqual(_http_get_no_redirect(link)[0], 404)
        parsed = urllib.parse.urlsplit(headers["Location"])
        self.assertEqual(parsed.hostname, "auth.openai.com")
        self.params = dict(urllib.parse.parse_qsl(parsed.query))
        callback = self.params["redirect_uri"]
        self.assertTrue(callback.startswith("http://127.0.0.1:"))
        query = urllib.parse.urlencode({"state": self.params["state"], "code": "test-code", "client_id": "client-issued-1"})
        for bad in ["state=wrong&code=bad", query + "&code=again", query + "&state=again", query + "&error=denied"]:
            self.assertEqual(_http_get_no_redirect(f"{callback}?{bad}")[0], 400)
        self.assertEqual(_http_get_no_redirect(f"{callback}?{query}")[0], 200)

    def sign_in(self, enable_plan=False):
        return login(self.store, enable_plan=enable_plan, open_url=self.browser)

    def save_session(self, **updates):
        record = ChatGPTAuthRecord(client_id="client-issued-1", subject="user-123", scope=(PLAN_USAGE_SCOPE,),
                                   access_token="old", refresh_token="old-refresh", expires_at=time.time() + 60)
        with self.store.locked():
            self.store.save(record.model_copy(update=updates))

    def test_login_and_logout_keep_the_issued_registration(self):
        record = self.sign_in()
        self.assertEqual(self.params["client_id"], DYNAMIC_CLIENT_ID)
        self.assertEqual(self.params["agent_name_hint"], "Aster Code Review")
        self.assertEqual(self.params["code_challenge_method"], "S256")
        form = self.requests[0]
        digest = hashlib.sha256(form["code_verifier"].encode()).digest()
        self.assertEqual(self.params["code_challenge"], base64.urlsafe_b64encode(digest).decode().rstrip("="))
        self.assertEqual(form["client_id"], record.client_id)
        self.assertEqual(form["redirect_uri"], self.params["redirect_uri"])
        self.assertEqual(stat.S_IMODE(self.store.path.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(self.store.path.parent.stat().st_mode), 0o700)
        self.assertTrue(logout(self.store))
        self.assertEqual(self.requests[-1]["token"], "refresh")
        self.assertEqual(self.store.load(), record.clear_session())
        self.sign_in()
        self.assertEqual(self.params["client_id"], record.client_id)
        self.assertEqual(self.params["ext_agent_host_id"], record.ext_agent_host_id)
        self.assertNotIn("agent_name_hint", self.params)

    def test_identity_mismatch_preserves_login(self):
        original = self.sign_in()
        for change in [{"sub": "other"}, {"aud": "other"}, {"iss": "bad"}, {"exp_offset": -100}, {"nonce": "other"}]:
            self.grant = change
            with self.assertRaises(ChatGPTAuthError):
                self.sign_in()
            self.assertEqual(self.store.load(), original)
        self.grant = {}
        self.jwks = {"keys": [_generate_rsa_jwk()[1]]}
        with self.assertRaises(ChatGPTAuthError):
            self.sign_in()
        self.assertEqual(self.store.load(), original)

    def test_missing_plan_scope_requires_explicit_consent(self):
        self.tokens["scope"] = "openid"
        self.sign_in()
        session = ChatGPTSession(self.store)
        with self.assertRaisesRegex(ChatGPTAuthError, "--enable-plan"):
            session.check_ready()
        self.tokens["scope"] += " " + PLAN_USAGE_SCOPE
        self.assertTrue(self.sign_in(enable_plan=True).has_plan_scope)
        self.assertEqual(self.params["prompt"], "consent")
        self.assertEqual(asyncio.run(session.access_token()), "access")

    def test_refresh_respects_earliest_time_and_rotates_both_tokens(self):
        self.save_session(earliest_refresh_at=time.time() + 40)
        session = ChatGPTSession(self.store)
        self.assertEqual(asyncio.run(session.access_token()), "old")
        self.assertFalse(self.requests)
        self.save_session()
        self.assertEqual(asyncio.run(session.access_token()), "access")
        self.assertEqual(self.store.load().refresh_token, "refresh")
        self.assertEqual(self.requests[0]["refresh_token"], "old-refresh")
        self.assertNotIn("scope", self.requests[0])
        self.assertEqual(asyncio.run(session.access_token()), "access")
        self.assertEqual(len(self.requests), 1)

    def test_singleflight_and_waiter_cancellation(self):
        self.save_session()
        session = ChatGPTSession(self.store)
        started, release = threading.Event(), threading.Event()
        respond = self.respond

        def delayed(request):
            started.set()
            self.assertTrue(release.wait(5))
            return respond(request)

        async def run():
            tasks = [asyncio.create_task(session.access_token()) for _ in range(4)]
            self.assertTrue(await asyncio.to_thread(started.wait, 5))
            tasks.append(asyncio.create_task(session.access_token()))
            tasks[0].cancel()
            with self.assertRaises(asyncio.CancelledError):
                await tasks[0]
            release.set()
            self.assertEqual(await asyncio.gather(*tasks[1:]), ["access"] * 4)

        with patch.object(self, "respond", side_effect=delayed):
            asyncio.run(run())
        self.assertEqual(len(self.requests), 1)

    def test_refresh_failure_is_shared_and_does_not_replay_a_consumed_token(self):
        self.save_session()
        session = ChatGPTSession(self.store)

        async def run():
            return await asyncio.gather(*(session.access_token() for _ in range(5)), return_exceptions=True)

        with patch.object(self, "respond", side_effect=httpx.ReadTimeout("timeout")) as send:
            results = asyncio.run(run())
            self.assertTrue(all(isinstance(e, ChatGPTAuthError) for e in results))
            with self.assertRaisesRegex(ChatGPTAuthError, "unknown"):
                asyncio.run(session.access_token())
            self.assertEqual(send.call_count, 1)

    def test_uncertain_server_error_does_not_replay_refresh_token(self):
        self.save_session()
        session = ChatGPTSession(self.store)
        with patch.object(self, "respond", return_value=httpx.Response(503)) as send:
            with self.assertRaisesRegex(ChatGPTAuthError, "may have rotated"):
                asyncio.run(session.access_token())
            with self.assertRaisesRegex(ChatGPTAuthError, "outcome unknown"):
                asyncio.run(session.access_token())
        self.assertEqual(send.call_count, 1)
        self.assertTrue(self.store.load().refresh_uncertain)

    def test_retry_only_the_validation_after_a_jwks_outage(self):
        self.save_session()
        self.tokens["id_token"] = _sign_id_token(self.private_key, nonce=None)
        session = ChatGPTSession(self.store)
        respond = self.respond

        def no_jwks(request):
            if request.url.path.endswith("/jwks.json"):
                return httpx.Response(503)
            return respond(request)

        with patch.object(self, "respond", side_effect=no_jwks):
            with self.assertRaises(ChatGPTAuthError):
                asyncio.run(session.access_token())
        self.assertTrue(self.store.load().pending_validation)
        self.assertEqual(asyncio.run(session.access_token()), "access")
        self.assertFalse(self.store.load().pending_validation)
        self.assertEqual(len(self.requests), 1)

    def test_revoked_refresh_token_clears_session(self):
        self.save_session()
        with patch.object(self, "respond", return_value=httpx.Response(400, json={"error": "invalid_grant"})):
            with self.assertRaisesRegex(ChatGPTAuthError, "revoked"):
                asyncio.run(ChatGPTSession(self.store).access_token())
        self.assertFalse(self.store.load().is_logged_in)
        self.assertEqual(self.store.load().client_id, "client-issued-1")

    def test_invalid_rotated_identity_requires_login_without_reusing_old_refresh_token(self):
        self.save_session()
        self.tokens["id_token"] = _sign_id_token(self.private_key, nonce=None, sub="other-user")
        session = ChatGPTSession(self.store)
        with self.assertRaisesRegex(ChatGPTAuthError, "identity verification failed"):
            asyncio.run(session.access_token())
        self.assertTrue(self.store.load().reauth_required)
        count = len(self.requests)
        with self.assertRaisesRegex(ChatGPTAuthError, "fresh authorization"):
            asyncio.run(session.access_token())
        self.assertEqual(len(self.requests), count)

        self.grant = {"sub": "other-user"}
        with self.assertRaisesRegex(ChatGPTAuthError, "identity verification failed"):
            self.sign_in()
        self.assertTrue(self.store.load().reauth_required)

        self.grant = {}
        self.tokens["access_token"] = "new-access"
        self.assertFalse(self.sign_in().reauth_required)
        self.assertEqual(asyncio.run(ChatGPTSession(self.store).access_token()), "new-access")

    def test_connection_failure_retries_before_send_then_preserves_session(self):
        self.save_session()
        previous = self.store.load()
        with (
            patch.object(self, "respond", side_effect=httpx.ConnectTimeout("timeout")) as send,
            patch("time.sleep") as delay,
            self.assertRaisesRegex(ChatGPTAuthError, "Cannot connect"),
        ):
            asyncio.run(ChatGPTSession(self.store).access_token())
        self.assertEqual(send.call_count, 4)
        self.assertEqual([args[0] for args, _ in delay.call_args_list], [1, 2, 4])
        self.assertEqual(self.store.load(), previous)

    def test_cross_process_lock_rechecks_after_rotation(self):
        self.save_session()
        ctx = multiprocessing.get_context("fork")
        held = ctx.Event()

        def rotate():
            with self.store.locked():
                record = self.store.load()
                self.store.save(record.model_copy(update={"refresh_uncertain": True}))
                held.set()
                time.sleep(0.2)
                self.store.save(record.model_copy(update={"access_token": "other", "expires_at": time.time() + 3600}))

        child = ctx.Process(target=rotate)
        child.start()
        try:
            self.assertTrue(held.wait(3))
            self.assertEqual(asyncio.run(ChatGPTSession(self.store).access_token()), "other")
        finally:
            child.join(5)
        self.assertEqual(child.exitcode, 0)
        self.assertFalse(self.requests)

    def test_reject_directory_symlink(self):
        self.store.path.parent.parent.mkdir(parents=True)
        self.store.path.parent.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(ChatGPTStoreError):
            self.save_session()

    def test_rejects_insecure_and_oversized_credential_files(self):
        self.save_session()
        os.chmod(self.store.path, 0o644)
        with self.assertRaises(ChatGPTStoreError):
            self.store.load()
        os.chmod(self.store.path, 0o600)
        self.store.path.write_bytes(b" " * (64 * 1024 + 1))
        with self.assertRaises(ChatGPTStoreError):
            self.store.load()

    def test_auth_cli_status_via_run_sh_requires_no_guidelines(self):
        acr_root = Path(__file__).resolve().parents[1]
        self.save_session()
        env = {**os.environ, "ACR_PYTHON": sys.executable, "XDG_CONFIG_HOME": str(self.store.path.parent.parent)}
        result = subprocess.run(
            ["bash", str(acr_root / "run.sh"), "auth", "status"], cwd=self.root,
            env=env, capture_output=True, text=True, check=True,
        )
        self.assertIn("Plan access authorized", result.stdout)
        self.assertIn(CHATGPT_USAGE_URL, result.stdout)
        self.assertNotIn("old-refresh", result.stdout)
