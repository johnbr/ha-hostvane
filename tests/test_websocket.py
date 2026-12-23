"""The card's websocket commands: the live snapshot and the process list."""

from __future__ import annotations

import copy
from datetime import timedelta
from unittest.mock import AsyncMock

from freezegun.api import FrozenDateTimeFactory
from pytest_homeassistant_custom_component.common import (
    MockConfigEntry,
    async_fire_time_changed,
)
from pytest_homeassistant_custom_component.typing import WebSocketGenerator

from homeassistant.core import HomeAssistant
from homeassistant.helpers import entity_registry as er

from custom_components.hostvane.api import HostvaneConnectionError, HostvaneNotSupported
from custom_components.hostvane.const import DEFAULT_SCAN_INTERVAL

from .conftest import METRICS


async def _setup(hass: HomeAssistant, entry: MockConfigEntry) -> str:
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    ent = er.async_get(hass).async_get("sensor.norm_status")
    assert ent and ent.device_id
    return ent.device_id


async def test_subscribe_sends_snapshots(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    """A snapshot at once, another after each poll; enabled entities only."""
    device_id = await _setup(hass, entry)
    ws = await hass_ws_client(hass)
    await ws.send_json({"id": 1, "type": "hostvane/subscribe", "device_id": device_id})
    assert (await ws.receive_json())["success"]
    first = (await ws.receive_json())["event"]
    assert first["name"] == "norm"
    assert first["state"] == "online"
    assert first["metrics"]["cpu"]["usage"] == 12.5
    assert first["info"]["kernel"] == "7.3.8-gentoo-x86_64"
    assert first["entities"]["cpu_usage"] == "sensor.norm_cpu_usage"
    assert "cpu_user" not in first["entities"]  # disabled by default

    newer = copy.deepcopy(METRICS)
    newer["cpu"]["usage"] = 50.0
    agent.metrics.side_effect = lambda window: copy.deepcopy(newer)
    freezer.tick(timedelta(seconds=DEFAULT_SCAN_INTERVAL))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()
    assert (await ws.receive_json())["event"]["metrics"]["cpu"]["usage"] == 50.0


async def test_subscribe_hides_command_lines(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    """Full command lines can hold passwords; every user can subscribe."""
    data = copy.deepcopy(METRICS)
    lead = {"pid": 7, "name": "ffmpeg", "user": "cam", "cpu": 9.0, "memory": 1}
    data["processes"] = {
        "total": 1,
        "top_cpu": [{**lead, "command": "ffmpeg rtsp://u:secret@cam"}],
        "top_memory": [],
    }
    agent.metrics.side_effect = lambda *_: copy.deepcopy(data)
    device_id = await _setup(hass, entry)
    ws = await hass_ws_client(hass)
    await ws.send_json({"id": 1, "type": "hostvane/subscribe", "device_id": device_id})
    assert (await ws.receive_json())["success"]
    procs = (await ws.receive_json())["event"]["metrics"]["processes"]
    assert procs["total"] == 1
    assert procs["top_cpu"] == [lead]


async def test_subscribe_unknown_device(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    """A device that isn't a loaded hostvane host is an error."""
    await _setup(hass, entry)
    ws = await hass_ws_client(hass)
    await ws.send_json({"id": 1, "type": "hostvane/subscribe", "device_id": "nope"})
    msg = await ws.receive_json()
    assert not msg["success"]
    assert msg["error"]["code"] == "not_found"


async def test_processes(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    """The top list comes from the agent, sorted and limited as asked."""
    device_id = await _setup(hass, entry)
    procs = [{"pid": 1, "name": "init", "cpu": 0.1, "memory": 1}]
    # names = "full": the command line must not reach the browser.
    raw = [{**procs[0], "command": "init --password=hunter2"}]
    agent.processes.return_value = {
        "age": 3.0,
        "cpu_window": 30,
        "hung": [],
        "processes": raw,
    }
    ws = await hass_ws_client(hass)
    await ws.send_json(
        {
            "id": 1,
            "type": "hostvane/processes",
            "device_id": device_id,
            "sort": "memory",
            "limit": 20,
        }
    )
    msg = await ws.receive_json()
    assert msg["success"]
    assert msg["result"] == {"age": 3.0, "processes": procs}
    agent.processes.assert_awaited_once_with("memory", 20)

    await ws.send_json(
        {"id": 2, "type": "hostvane/processes", "device_id": device_id, "limit": 500}
    )
    assert not (await ws.receive_json())["success"]  # over the cap


async def test_processes_errors(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    """Collection switched off, or the host not answering."""
    device_id = await _setup(hass, entry)
    ws = await hass_ws_client(hass)
    agent.processes.side_effect = HostvaneNotSupported("/v1/processes")
    await ws.send_json({"id": 1, "type": "hostvane/processes", "device_id": device_id})
    assert (await ws.receive_json())["error"]["code"] == "not_supported"
    agent.processes.side_effect = HostvaneConnectionError("timeout")
    await ws.send_json({"id": 2, "type": "hostvane/processes", "device_id": device_id})
    assert (await ws.receive_json())["error"]["code"] == "unavailable"
