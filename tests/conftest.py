"""Fixtures: a fake agent behind HostvaneClient."""

from __future__ import annotations

import asyncio
import copy
from collections.abc import Generator
from typing import Any
from unittest.mock import AsyncMock, patch

import pytest
from pytest_homeassistant_custom_component.common import MockConfigEntry

from custom_components.hostvane.const import CONF_FINGERPRINT, CONF_TOKEN, DOMAIN

HOST_ID = "a1b2c3d4e5f60718293a4b5c"
TOKEN = "ab" * 32
FP = "3e" * 32
PAIRING = f"hostvane://172.31.0.3:9640?token={TOKEN}&fp=sha256:{FP}"

INFO: dict[str, Any] = {
    "api": 1,
    "agent_version": "0.1.0",
    "host_id": HOST_ID,
    "hostname": "norm.example.net",
    "boot_id": "boot-1",
    "kernel": "7.3.8-gentoo-x86_64",
    "os": {"pretty_name": "Gentoo Linux"},
    "hardware": {"vendor": "ASUS", "product": "PN64"},
    "capabilities": ["cpu", "memory", "events"],
}

METRICS: dict[str, Any] = {
    "api": 1,
    "host_id": HOST_ID,
    "boot_id": "boot-1",
    "window": 30,
    "cpu": {"usage": 12.5, "user": 8.0, "system": 4.5, "iowait": 1.2, "steal": 0.0},
    "load": {"1m": 0.5, "5m": 0.6, "15m": 0.7},
    "memory": {
        "total": 32 * 2**30,
        "used": 12 * 2**30,
        "available": 20 * 2**30,
        "used_percent": 37.2,
        "swap_total": 20 * 2**30,
        "swap_used_percent": 4.0,
    },
    "filesystems": [
        {"id": "root", "mount": "/", "used_percent": 33.5, "available": 200 * 2**30},
    ],
    "network": [
        {
            "name": "eth0",
            "rx_bytes_per_s": 1000.0,
            "tx_bytes_per_s": 2000.0,
            "rx_errors": 0,
            "tx_errors": 0,
            "rx_dropped": 0,
            "tx_dropped": 0,
        }
    ],
    "temperatures": [
        {
            "id": "coretemp_package_id_0",
            "chip": "coretemp",
            "label": "Package id 0",
            "celsius": 45.0,
            "cpu": True,
        },
        {"id": "nvme_composite", "chip": "nvme", "label": "Composite", "celsius": 38.0},
    ],
    "uptime": {"boot_time": 1765000000, "seconds": 100000},
}


@pytest.fixture(autouse=True)
def auto_enable_custom_integrations(enable_custom_integrations: None) -> None:
    """Load custom_components/ in every test."""


@pytest.fixture
def agent() -> Generator[AsyncMock]:
    """Patch the client: info() and metrics() return copies of the fixtures."""
    with (
        patch("custom_components.hostvane.HostvaneClient", autospec=True) as cls,
        patch("custom_components.hostvane.config_flow.HostvaneClient", new=cls),
    ):
        client = cls.return_value
        client.info.side_effect = lambda: copy.deepcopy(INFO)
        client.metrics.side_effect = lambda window: copy.deepcopy(METRICS)

        async def no_events(instance, since, wait):
            # Like an agent with nothing to say: hold the request open.
            await asyncio.Event().wait()

        client.events.side_effect = no_events
        yield client


@pytest.fixture
def entry() -> MockConfigEntry:
    """A paired host."""
    return MockConfigEntry(
        domain=DOMAIN,
        unique_id=HOST_ID,
        title="norm",
        data={
            "host": "172.31.0.3",
            "port": 9640,
            CONF_TOKEN: TOKEN,
            CONF_FINGERPRINT: FP,
        },
    )
