"""Live readings: to the cards that ask, and nowhere else."""

from __future__ import annotations

import asyncio
import copy
from collections.abc import Generator
from typing import Any
from unittest.mock import AsyncMock, patch

import pytest
from pytest_homeassistant_custom_component.common import MockConfigEntry
from pytest_homeassistant_custom_component.typing import WebSocketGenerator

from homeassistant.core import HomeAssistant
from homeassistant.helpers import entity_registry as er

from custom_components.hostvane.api import HostvaneConnectionError
from custom_components.hostvane.const import STATE_ASLEEP
from custom_components.hostvane.realtime import LIVE_KEYS

from .conftest import METRICS


class LiveAgent:
    """Answers `live` when the test takes a sample, as the agent does."""

    def __init__(self) -> None:
        self.samples: asyncio.Queue[dict[str, Any] | Exception] = asyncio.Queue()
        self.windows: list[int] = []

    async def live(self, window: int) -> dict[str, Any]:
        self.windows.append(window)
        sample = await self.samples.get()
        if isinstance(sample, Exception):
            raise sample
        return sample

    def sample(self, cpu: float, **extra: Any) -> None:
        m = copy.deepcopy(METRICS)
        m["cpu"]["usage"] = cpu
        self.samples.put_nowait({**m, "live": True, "time": 1000.0 + cpu, **extra})


@pytest.fixture(autouse=True)
def no_waits() -> Generator[None]:
    """The loop's own pauses, cut to nothing."""
    with (
        patch("custom_components.hostvane.realtime.MIN_GAP", 0),
        patch("custom_components.hostvane.realtime.RETRY", 0.01),
    ):
        yield


@pytest.fixture
def live(agent: AsyncMock) -> LiveAgent:
    """An agent that can go live."""
    fake = LiveAgent()
    agent.live.side_effect = fake.live
    return fake


async def _setup(hass: HomeAssistant, entry: MockConfigEntry) -> str:
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    ent = er.async_get(hass).async_get("sensor.norm_status")
    assert ent and ent.device_id
    return ent.device_id


async def _watch(ws: Any, msg_id: int, device_id: str) -> None:
    await ws.send_json(
        {"id": msg_id, "type": "hostvane/realtime", "device_id": device_id}
    )
    assert (await ws.receive_json())["success"]


async def test_live_readings_reach_the_card_only(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    live: LiveAgent,
    entry: MockConfigEntry,
) -> None:
    """Every sample is sent; no entity is written and no poll is made."""
    device_id = await _setup(hass, entry)
    coordinator = entry.runtime_data
    polls, before = agent.metrics.await_count, coordinator.data

    def written() -> dict[str, float]:
        """When each entity last wrote its state, changed or not."""
        return {s.entity_id: s.last_reported_timestamp for s in hass.states.async_all()}

    entities = written()
    assert len(entities) > 10
    assert not coordinator.realtime.running

    ws = await hass_ws_client(hass)
    await _watch(ws, 1, device_id)
    for cpu in (20.0, 90.0, 35.0):
        live.sample(cpu)
        event = (await ws.receive_json())["event"]
        assert event["interval"] == 1
        assert event["metrics"]["cpu"]["usage"] == cpu
        assert event["metrics"]["network"] == METRICS["network"]
        # Slower collectors' readings stay with the coordinator's polls.
        assert set(event["metrics"]) <= {*LIVE_KEYS, "gpus"}
        assert "filesystems" not in event["metrics"]

    await hass.async_block_till_done()
    assert written() == entities
    assert hass.states.get("sensor.norm_cpu_usage").state == "12.5"
    assert agent.metrics.await_count == polls
    assert coordinator.data is before
    assert coordinator.history.t == []


async def test_gpus_are_live_only_when_read_for_it(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    live: LiveAgent,
    entry: MockConfigEntry,
) -> None:
    """An older agent's GPU reading can be a minute old: it isn't live."""
    device_id = await _setup(hass, entry)
    ws = await hass_ws_client(hass)
    await _watch(ws, 1, device_id)
    gpus = [{"id": "gpu0", "utilization": 64.0}]
    live.sample(1.0, gpus=gpus)
    assert "gpus" not in (await ws.receive_json())["event"]["metrics"]
    live.sample(2.0, gpus=gpus, collectors={"gpu_live": True})
    assert (await ws.receive_json())["event"]["metrics"]["gpus"] == gpus


async def test_one_loop_however_many_cards(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    live: LiveAgent,
    entry: MockConfigEntry,
) -> None:
    """Two cards share each sample; the loop ends with the last of them."""
    device_id = await _setup(hass, entry)
    feed = entry.runtime_data.realtime
    one, two = await hass_ws_client(hass), await hass_ws_client(hass)
    await _watch(one, 1, device_id)
    await _watch(two, 1, device_id)
    live.sample(42.0)
    for ws in (one, two):
        assert (await ws.receive_json())["event"]["metrics"]["cpu"]["usage"] == 42.0
    assert len(live.windows) == 2  # one answered, one waiting

    # One card unsubscribes, the other's browser just goes away.
    await one.send_json({"id": 2, "type": "unsubscribe_events", "subscription": 1})
    assert (await one.receive_json())["success"]
    assert feed.running
    await two.close()
    await hass.async_block_till_done()
    assert not feed.running

    # And it can start again.
    await _watch(one, 3, device_id)
    assert feed.running
    live.sample(43.0)
    assert (await one.receive_json())["event"]["metrics"]["cpu"]["usage"] == 43.0


async def test_older_agent_is_asked_at_its_own_pace(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    """It ignores `live` and answers at once: don't ask again at once."""
    agent.live.side_effect = lambda window: copy.deepcopy(METRICS)
    device_id = await _setup(hass, entry)
    ws = await hass_ws_client(hass)
    await _watch(ws, 1, device_id)
    assert (await ws.receive_json())["event"]["interval"] == 5
    await asyncio.sleep(0.2)
    agent.live.assert_awaited_once_with(5)


async def test_errors_and_another_host_are_skipped(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    live: LiveAgent,
    entry: MockConfigEntry,
) -> None:
    """A lost request or a stranger's readings are not sent; it carries on."""
    device_id = await _setup(hass, entry)
    ws = await hass_ws_client(hass)
    await _watch(ws, 1, device_id)
    live.samples.put_nowait(HostvaneConnectionError("timeout"))
    live.sample(99.0, host_id="somebody-else")
    live.sample(50.0)
    assert (await ws.receive_json())["event"]["metrics"]["cpu"]["usage"] == 50.0
    # Saying how the host is remains the coordinator's job.
    assert entry.runtime_data.state == "online"


async def test_not_asked_while_the_host_sleeps(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    live: LiveAgent,
    entry: MockConfigEntry,
) -> None:
    """Requests to a sleeping host only wait for their timeout."""
    device_id = await _setup(hass, entry)
    coordinator = entry.runtime_data
    coordinator._set_state(STATE_ASLEEP)
    ws = await hass_ws_client(hass)
    await _watch(ws, 1, device_id)
    await asyncio.sleep(0.1)
    assert live.windows == []
    coordinator._set_state("online")
    live.sample(10.0)
    assert (await ws.receive_json())["event"]["metrics"]["cpu"]["usage"] == 10.0


async def test_unload_ends_the_feed(
    hass: HomeAssistant,
    hass_ws_client: WebSocketGenerator,
    live: LiveAgent,
    entry: MockConfigEntry,
) -> None:
    """The card is told, so it doesn't show a frozen reading as live."""
    device_id = await _setup(hass, entry)
    feed = entry.runtime_data.realtime
    ws = await hass_ws_client(hass)
    await _watch(ws, 1, device_id)
    assert await hass.config_entries.async_unload(entry.entry_id)
    assert (await ws.receive_json())["event"] == {"ended": True}
    assert not feed.running
    # Nothing is loaded to watch now.
    await ws.send_json({"id": 2, "type": "hostvane/realtime", "device_id": device_id})
    assert (await ws.receive_json())["error"]["code"] == "not_found"
