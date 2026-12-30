"""Host states driven by the agent's event stream."""

from __future__ import annotations

import copy
from datetime import timedelta
from typing import Any
from unittest.mock import AsyncMock

import pytest
from freezegun.api import FrozenDateTimeFactory
from pytest_homeassistant_custom_component.common import (
    MockConfigEntry,
    async_fire_time_changed,
)

from homeassistant.config_entries import ConfigEntryState
from homeassistant.core import HomeAssistant

from custom_components.hostvane.api import HostvaneConnectionError
from custom_components.hostvane.const import DEFAULT_SCAN_INTERVAL
from custom_components.hostvane.coordinator import host_store

from .conftest import INFO, METRICS

INSTANCE = "0011223344556677"


def status(hass: HomeAssistant) -> str:
    return hass.states.get("sensor.norm_status").state


def cpu(hass: HomeAssistant) -> str:
    return hass.states.get("sensor.norm_cpu_usage").state


async def setup(hass: HomeAssistant, entry: MockConfigEntry) -> Any:
    if hass.config_entries.async_get_entry(entry.entry_id) is None:
        entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    coordinator = entry.runtime_data
    # First contact: the agent's history is not news.
    await coordinator.handle_batch(
        {"instance": INSTANCE, "seq": 1, "reset": True, "events": []}
    )
    return coordinator


async def send(hass: HomeAssistant, coordinator: Any, *events: dict) -> None:
    seq = coordinator._seq
    numbered = [{**e, "seq": seq + i + 1} for i, e in enumerate(events)]
    await coordinator.handle_batch(
        {
            "instance": INSTANCE,
            "seq": seq + len(events),
            "reset": False,
            "events": numbered,
        }
    )
    await hass.async_block_till_done()


async def tick(hass: HomeAssistant, freezer: FrozenDateTimeFactory, s: int) -> None:
    freezer.tick(timedelta(seconds=s))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()


async def test_suspend_holds_values_then_resume(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    coordinator = await setup(hass, entry)
    await send(hass, coordinator, {"event": "suspend"})
    assert status(hass) == "asleep"
    assert coordinator.update_interval == timedelta(seconds=300)

    agent.metrics.side_effect = HostvaneConnectionError("no route to host")
    await tick(hass, freezer, 301)
    assert status(hass) == "asleep"
    assert cpu(hass) == "12.5"

    agent.metrics.side_effect = lambda window: copy.deepcopy(METRICS)
    await send(hass, coordinator, {"event": "resume", "slept": 3600})
    assert status(hass) == "online"
    assert coordinator.update_interval == timedelta(seconds=DEFAULT_SCAN_INTERVAL)


async def test_suspend_without_hold(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    entry.add_to_hass(hass)
    hass.config_entries.async_update_entry(entry, options={"hold_while_asleep": False})
    coordinator = await setup(hass, entry)
    await send(hass, coordinator, {"event": "suspend"})
    agent.metrics.side_effect = HostvaneConnectionError("no route to host")
    await tick(hass, freezer, 301)
    assert status(hass) == "asleep"
    assert cpu(hass) == "unavailable"


async def test_pending_suspend_stays_asleep(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    """Other sleep hooks are slow: the agent still answers, saying so."""
    coordinator = await setup(hass, entry)
    await send(hass, coordinator, {"event": "suspend"})
    m = copy.deepcopy(METRICS)
    m["suspend"] = {"pending": True}
    agent.metrics.side_effect = lambda window: copy.deepcopy(m)
    # An empty long-poll answer while the hooks run must not wake it either.
    await coordinator.handle_batch(
        {"instance": INSTANCE, "seq": coordinator._seq, "suspending": True}
    )
    await tick(hass, freezer, 301)
    assert status(hass) == "asleep"
    await hass.async_block_till_done()
    saved = await host_store(hass, entry.entry_id).async_load()
    assert saved["metrics"]["suspend"] == {"pending": True}


async def test_answer_while_asleep_means_awake(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    """The resume event was lost, but the agent answering at all is enough."""
    coordinator = await setup(hass, entry)
    await send(hass, coordinator, {"event": "suspend"})
    await coordinator.handle_batch(
        {"instance": INSTANCE, "seq": coordinator._seq, "events": []}
    )
    await hass.async_block_till_done()
    assert status(hass) == "online"


async def test_reboot_then_back(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    coordinator = await setup(hass, entry)
    await send(hass, coordinator, {"event": "stopping", "reason": "reboot"})
    assert status(hass) == "rebooting"

    agent.metrics.side_effect = HostvaneConnectionError("refused")
    await tick(hass, freezer, DEFAULT_SCAN_INTERVAL + 1)
    assert status(hass) == "rebooting"
    assert cpu(hass) == "unavailable"

    agent.info.side_effect = lambda: {**INFO, "boot_id": "boot-2"}
    agent.metrics.side_effect = lambda window: {
        **copy.deepcopy(METRICS),
        "boot_id": "boot-2",
    }
    # The restarted agent is a new instance.
    await coordinator.handle_batch(
        {"instance": "ffee", "seq": 1, "reset": True, "events": []}
    )
    await hass.async_block_till_done()
    assert status(hass) == "online"


async def test_reboot_that_never_returns_goes_offline(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    coordinator = await setup(hass, entry)
    await send(hass, coordinator, {"event": "stopping", "reason": "reboot"})
    agent.metrics.side_effect = HostvaneConnectionError("refused")
    await tick(hass, freezer, 600)
    assert status(hass) == "rebooting"
    await tick(hass, freezer, 400)
    assert status(hass) == "offline"


async def test_service_stop(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
    caplog: pytest.LogCaptureFixture,
) -> None:
    coordinator = await setup(hass, entry)
    await send(hass, coordinator, {"event": "stopping", "reason": "service"})
    assert status(hass) == "stopped"
    # Announced: its readings end now, before any poll fails.
    assert cpu(hass) == "unavailable"
    agent.metrics.side_effect = HostvaneConnectionError("refused")
    await tick(hass, freezer, DEFAULT_SCAN_INTERVAL + 1)
    assert status(hass) == "stopped"
    assert cpu(hass) == "unavailable"
    # An expected outage: no "Error fetching" in the log.
    assert "Error fetching" not in caplog.text


async def test_ha_restart_while_asleep(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    """The host went to sleep, then HA restarted: start from the cache."""
    cached = copy.deepcopy(METRICS)
    cached["cpu"]["usage"] = 7.0
    await host_store(hass, entry.entry_id).async_save(
        {
            "info": INFO,
            "state": "asleep",
            "since": "2026-12-10T06:00:00+00:00",
            "metrics": cached,
        }
    )
    agent.info.side_effect = HostvaneConnectionError("no route to host")
    agent.metrics.side_effect = HostvaneConnectionError("no route to host")
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    assert entry.state is ConfigEntryState.LOADED
    assert status(hass) == "asleep"
    assert cpu(hass) == "7.0"
    since = hass.states.get("sensor.norm_status").attributes["since"]
    assert since.startswith("2026-12-10T06:00")


async def test_ha_restart_while_offline_is_not_ready(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
) -> None:
    await host_store(hass, entry.entry_id).async_save(
        {"info": INFO, "state": "offline", "metrics": None}
    )
    agent.info.side_effect = HostvaneConnectionError("no route to host")
    entry.add_to_hass(hass)
    await hass.config_entries.async_setup(entry.entry_id)
    assert entry.state is ConfigEntryState.SETUP_RETRY


async def test_unannounced_silence_is_offline(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    await setup(hass, entry)
    agent.metrics.side_effect = HostvaneConnectionError("timeout")
    await tick(hass, freezer, DEFAULT_SCAN_INTERVAL + 1)
    assert status(hass) == "offline"


@pytest.mark.parametrize(
    ("event", "reason"),
    [("ups", "rack: online → on_battery"), ("packages", "portage 14/18 llvm-23.1.3")],
)
async def test_news_event_polls_at_once(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    event: str,
    reason: str,
) -> None:
    """A UPS going onto battery, or the next package: read it now."""
    coordinator = await setup(hass, entry)
    calls = agent.metrics.call_count
    await send(hass, coordinator, {"event": event, "reason": reason})
    assert agent.metrics.call_count > calls
    assert status(hass) == "online"
