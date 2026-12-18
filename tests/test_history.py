"""The fine-step history: buffered per poll, sent to the card, never recorded."""

from __future__ import annotations

import copy
import time
from datetime import timedelta
from typing import Any
from unittest.mock import AsyncMock

from freezegun.api import FrozenDateTimeFactory
from pytest_homeassistant_custom_component.common import (
    MockConfigEntry,
    async_fire_time_changed,
)
from pytest_homeassistant_custom_component.typing import WebSocketGenerator

from homeassistant.core import HomeAssistant
from homeassistant.helpers import entity_registry as er

from custom_components.hostvane.const import DEFAULT_SCAN_INTERVAL
from custom_components.hostvane.history import KEEP, HistoryBuffer

from .conftest import INFO, METRICS


def _series(t: list[float], nics: tuple[str, ...] = ("eth0",)) -> dict[str, Any]:
    return {
        "step": 10.0,
        "t": t,
        "cpu": [float(x % 100) for x in t],
        "iowait": [0.5] * len(t),
        "memory": [40.0] * len(t),
        "network": [
            {"name": n, "rx": [100.0] * len(t), "tx": [200.0] * len(t)} for n in nics
        ],
    }


def test_buffer_appends_skips_repeats_and_trims() -> None:
    """Overlapping batches add only new points; a day is kept."""
    b = HistoryBuffer()
    b.extend(_series([10.0, 20.0, 30.0]))
    b.extend(_series([20.0, 30.0, 40.0]))
    assert b.t == [10.0, 20.0, 30.0, 40.0]
    assert b.since(25.0)["cpu"] == [30.0, 40.0]
    assert b.since(40.0) is None
    # A new interface appears: its earlier points are null.
    b.extend(_series([50.0], ("eth0", "wlan0")))
    assert b.since(0.0)["network"]["wlan0"]["rx"] == [None, None, None, None, 100.0]
    b.extend(_series([49.0 + KEEP]))
    assert b.t == [50.0, 49.0 + KEEP]
    assert b.net["wlan0"][0] == [100.0, None]
    # A day later still: the gone interface, all nulls now, is dropped.
    b.extend(_series([50.0 + KEEP]))
    assert b.t == [49.0 + KEEP, 50.0 + KEEP]
    assert len(b.cols["memory"]) == 2
    assert "wlan0" not in b.net


async def test_poll_fetches_history_for_the_card(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    """history_since follows the buffer; the card gets it, entities don't."""
    info = copy.deepcopy(INFO)
    info["capabilities"] = [*info["capabilities"], "history"]
    agent.info.side_effect = lambda: copy.deepcopy(info)
    start = time.time()
    calls: list[float | None] = []

    def metrics(window: int, since: float | None = None) -> dict[str, Any]:
        calls.append(since)
        m = copy.deepcopy(METRICS)
        m["cpu_peak"] = 61.5
        base = start + 10 * len(calls)
        m["history"] = _series([base - 10, base])
        return m

    agent.metrics.side_effect = metrics
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    assert calls[0] == 0.0  # everything the agent holds
    assert hass.states.get("sensor.norm_cpu_usage_peak").state == "61.5"
    coordinator = entry.runtime_data
    assert "history" not in coordinator.data

    freezer.tick(timedelta(seconds=DEFAULT_SCAN_INTERVAL))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()
    assert calls[-1] == coordinator.history.t[-2]  # newest of the batch before

    device_id = er.async_get(hass).async_get("sensor.norm_status").device_id
    ws = await hass_ws_client(hass)
    await ws.send_json(
        {"id": 1, "type": "hostvane/subscribe", "device_id": device_id, "hours": 24}
    )
    assert (await ws.receive_json())["success"]
    first = (await ws.receive_json())["event"]
    assert first["history"]["t"] == coordinator.history.t
    assert first["history"]["network"]["eth0"]["tx"][0] == 200.0

    freezer.tick(timedelta(seconds=DEFAULT_SCAN_INTERVAL))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()
    nxt = (await ws.receive_json())["event"]
    assert nxt["history"]["t"] == coordinator.history.t[-1:]  # only what is new
