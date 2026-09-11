"""Single-account ChatGPT registration and rotating credentials."""

from __future__ import annotations

import fcntl
import os
import stat
import tempfile
import uuid
from contextlib import contextmanager
from pathlib import Path
from typing import Iterator

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator


PLAN_USAGE_SCOPE = "chatgpt.tokens.use.direct"
MAX_CREDENTIAL_FILE_SIZE = 64 * 1024


class ChatGPTStoreError(RuntimeError):
    """A local credentials error, safe to report without the file contents."""


class ChatGPTAuthRecord(BaseModel):
    """Logout preserves the installation, issued client ID and verified subject."""

    model_config = ConfigDict(frozen=True, extra="forbid", allow_inf_nan=False, strict=True)

    ext_agent_host_id: str = Field(default_factory=lambda: uuid.uuid4().urn)
    client_id: str | None = None
    subject: str | None = None
    nonce: str | None = Field(default=None, repr=False)
    access_token: str | None = Field(default=None, repr=False)
    refresh_token: str | None = Field(default=None, repr=False)
    id_token: str | None = Field(default=None, repr=False)
    scope: tuple[str, ...] = ()
    expires_at: float = 0
    earliest_refresh_at: float = 0
    refresh_uncertain: bool = False
    reauth_required: bool = False
    pending_validation: bool = False

    @field_validator("ext_agent_host_id")
    @classmethod
    def validate_host_id(cls, value: str) -> str:
        try:
            host_id = uuid.UUID(value.removeprefix("urn:uuid:"))
        except ValueError as exc:
            raise ValueError("invalid ChatGPT installation identifier") from exc
        if value != host_id.urn or host_id.version != 4 or host_id.variant != uuid.RFC_4122:
            raise ValueError("invalid ChatGPT installation identifier")
        return value

    @property
    def is_logged_in(self) -> bool:
        return bool(self.client_id and self.subject and self.access_token)

    @property
    def has_plan_scope(self) -> bool:
        return PLAN_USAGE_SCOPE in self.scope

    def clear_session(self) -> ChatGPTAuthRecord:
        return ChatGPTAuthRecord(
            ext_agent_host_id=self.ext_agent_host_id,
            client_id=self.client_id,
            subject=self.subject,
        )


class ChatGPTCredentialStore:
    """Serialize read/modify/write operations on a stable, separate lock file."""

    def __init__(self, path: Path | None = None):
        base = Path(os.getenv("XDG_CONFIG_HOME", ""))
        if not base.is_absolute():
            base = Path.home() / ".config"
        self.path = path or base / "acr" / "chatgpt.json"

    @contextmanager
    def locked(self) -> Iterator[None]:
        try:
            parent = self.path.parent
            if not parent.is_absolute():
                raise ChatGPTStoreError("Use an absolute XDG_CONFIG_HOME for ChatGPT credentials.")
            parent.mkdir(parents=True, mode=0o700, exist_ok=True)
            if parent.is_symlink():
                raise ChatGPTStoreError("Refusing to store ChatGPT credentials in a symlink.")
            parent.chmod(0o700)
            fd = os.open(self.path.with_suffix(".lock"), os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        except OSError as exc:
            raise ChatGPTStoreError("Cannot open the ChatGPT credential lock.") from exc
        # Closing the descriptor unlocks even on errors or interrupted writes.
        with os.fdopen(fd, "r+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            yield

    def load(self) -> ChatGPTAuthRecord:
        try:
            fd = os.open(self.path, os.O_RDONLY | os.O_NOFOLLOW)
            with os.fdopen(fd, "rb") as stream:
                metadata = os.fstat(stream.fileno())
                if (
                    not stat.S_ISREG(metadata.st_mode)
                    or metadata.st_uid != os.geteuid()
                    or metadata.st_mode & 0o077
                    or metadata.st_size > MAX_CREDENTIAL_FILE_SIZE
                ):
                    raise ChatGPTStoreError("ChatGPT credentials must be an owner-only regular file.")
                return ChatGPTAuthRecord.model_validate_json(stream.read(MAX_CREDENTIAL_FILE_SIZE + 1))
        except FileNotFoundError:
            return ChatGPTAuthRecord()
        except (OSError, ValidationError):
            raise ChatGPTStoreError("Cannot read ChatGPT credentials. Check the private credential file.") from None

    def save(self, record: ChatGPTAuthRecord) -> None:
        """Write inside locked(). mkstemp creates an owner-only file on the same filesystem."""
        try:
            fd, temp = tempfile.mkstemp(dir=self.path.parent, prefix=".chatgpt-")
            try:
                with os.fdopen(fd, "w", encoding="utf-8") as stream:
                    stream.write(record.model_dump_json())
                    stream.flush()
                    os.fsync(stream.fileno())
                os.replace(temp, self.path)
                directory_fd = os.open(self.path.parent, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(directory_fd)
                finally:
                    os.close(directory_fd)
            finally:
                Path(temp).unlink(missing_ok=True)
        except OSError as exc:
            raise ChatGPTStoreError("Cannot save ChatGPT credentials.") from exc
