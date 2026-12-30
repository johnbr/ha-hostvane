"""Async client for the hostvane agent API."""

from __future__ import annotations

import asyncio
from typing import Any

import aiohttp

from .const import REQUEST_TIMEOUT


class HostvaneError(Exception):
    """Base class for agent errors."""


class HostvaneConnectionError(HostvaneError):
    """The agent could not be reached or answered with an error."""


class HostvaneNotSupported(HostvaneError):
    """The agent is too old for this endpoint."""


class HostvaneAuthError(HostvaneError):
    """The agent rejected the token, or presented a different certificate."""


class HostvaneClient:
    """Talks to one agent. Certificate trust is the pinned fingerprint."""

    def __init__(
        self,
        session: aiohttp.ClientSession,
        host: str,
        port: int,
        token: str,
        fingerprint: str | None,
    ) -> None:
        """Store the connection settings."""
        self._session = session
        self._token = token
        url_host = f"[{host}]" if ":" in host else host
        if fingerprint:
            self._base = f"https://{url_host}:{port}"
            self._ssl: aiohttp.Fingerprint | bool = aiohttp.Fingerprint(
                bytes.fromhex(fingerprint)
            )
        else:
            self._base = f"http://{url_host}:{port}"
            self._ssl = False

    async def _get(
        self,
        path: str,
        params: dict[str, str] | None = None,
        timeout: float = REQUEST_TIMEOUT,
    ) -> Any:
        try:
            async with asyncio.timeout(timeout):
                async with self._session.get(
                    self._base + path,
                    params=params,
                    headers={"Authorization": f"Bearer {self._token}"},
                    ssl=self._ssl,
                ) as resp:
                    if resp.status == 401:
                        raise HostvaneAuthError("token rejected")
                    if resp.status == 404:
                        raise HostvaneNotSupported(path)
                    if resp.status != 200:
                        raise HostvaneConnectionError(f"HTTP {resp.status}")
                    data = await resp.json()
        except aiohttp.ServerFingerprintMismatch as err:
            raise HostvaneAuthError("certificate fingerprint changed") from err
        except (aiohttp.ClientError, TimeoutError, ValueError) as err:
            raise HostvaneConnectionError(str(err) or type(err).__name__) from err
        if not isinstance(data, dict):
            raise HostvaneConnectionError("unexpected response")
        return data

    async def info(self) -> dict[str, Any]:
        """Identity, hardware and inventory."""
        return await self._get("/v1/info")

    async def events(
        self, instance: str | None, since: int, wait: int
    ) -> dict[str, Any]:
        """Long-poll: returns when there is an event newer than `since`."""
        params = {"since": str(since), "timeout": str(wait)}
        if instance:
            params["instance"] = instance
        return await self._get("/v1/events", params, timeout=wait + REQUEST_TIMEOUT)

    async def metrics(
        self, window: int, history_since: float | None = None
    ) -> dict[str, Any]:
        """Every reading, rates averaged over `window` seconds."""
        params = {"window": str(window)}
        if history_since is not None:
            params["history_since"] = repr(history_since)
        return await self._get("/v1/metrics", params)

    async def live(self, window: int) -> dict[str, Any]:
        """The agent's next sample, a second after the last; asking keeps it
        sampling that fast. An agent that can't answers at once, with rates
        over `window` seconds and without `live` set."""
        return await self._get("/v1/metrics", {"live": "1", "window": str(window)})

    async def processes(self, sort: str, limit: int) -> dict[str, Any]:
        """The last process scan, sorted by cpu or memory."""
        return await self._get("/v1/processes", {"sort": sort, "limit": str(limit)})
