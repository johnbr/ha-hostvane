"""Setup, entities and the coordinator's failure modes."""

from __future__ import annotations

import copy
from datetime import timedelta
from unittest.mock import AsyncMock

from freezegun.api import FrozenDateTimeFactory
from pytest_homeassistant_custom_component.common import (
    MockConfigEntry,
    async_fire_time_changed,
)

from homeassistant.config_entries import ConfigEntryState
from homeassistant.core import HomeAssistant
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er

from custom_components.hostvane.api import HostvaneAuthError, HostvaneConnectionError
from custom_components.hostvane.const import DEFAULT_SCAN_INTERVAL, DOMAIN

from .conftest import HOST_ID, INFO, METRICS


def _device(hass: HomeAssistant) -> dr.DeviceEntry:
    entry = hass.config_entries.async_entries(DOMAIN)[0]
    return next(
        d
        for d in dr.async_entries_for_config_entry(dr.async_get(hass), entry.entry_id)
        if (DOMAIN, HOST_ID) in d.identifiers
    )


async def _setup(hass: HomeAssistant, entry: MockConfigEntry) -> None:
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()


async def _tick(hass: HomeAssistant, freezer: FrozenDateTimeFactory) -> None:
    freezer.tick(timedelta(seconds=DEFAULT_SCAN_INTERVAL + 1))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()


async def test_entities(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    await _setup(hass, entry)
    assert entry.state is ConfigEntryState.LOADED

    assert hass.states.get("sensor.norm_status").state == "online"
    assert hass.states.get("sensor.norm_cpu_usage").state == "12.5"
    assert hass.states.get("sensor.norm_memory_usage").state == "37.2"
    assert hass.states.get("sensor.norm_swap_usage").state == "4.0"
    assert hass.states.get("sensor.norm_disk_root_usage").state == "33.5"
    assert hass.states.get("sensor.norm_cpu_temperature").state == "45.0"
    assert hass.states.get("sensor.norm_kernel").state == "7.3.8-gentoo-x86_64"
    assert hass.states.get("sensor.norm_eth0_received") is not None
    # Long tail is registered but disabled.
    ent_reg = er.async_get(hass)
    nvme = ent_reg.async_get("sensor.norm_nvme_composite_temperature")
    assert nvme.disabled_by is er.RegistryEntryDisabler.INTEGRATION

    device = _device(hass)
    assert device.name == "norm"
    assert device.sw_version == "7.3.8-gentoo-x86_64"
    agent.metrics.assert_called_with(DEFAULT_SCAN_INTERVAL)


async def test_no_swap_no_entity(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    m = copy.deepcopy(METRICS)
    m["memory"]["swap_total"] = 0
    m["memory"]["swap_used_percent"] = None
    agent.metrics.side_effect = lambda window: copy.deepcopy(m)
    await _setup(hass, entry)
    assert hass.states.get("sensor.norm_swap_usage") is None


async def test_offline_then_back(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    await _setup(hass, entry)
    agent.metrics.side_effect = HostvaneConnectionError("down")
    await _tick(hass, freezer)
    assert hass.states.get("sensor.norm_status").state == "offline"
    assert hass.states.get("sensor.norm_cpu_usage").state == "unavailable"

    agent.metrics.side_effect = lambda window: copy.deepcopy(METRICS)
    await _tick(hass, freezer)
    assert hass.states.get("sensor.norm_status").state == "online"
    assert hass.states.get("sensor.norm_cpu_usage").state == "12.5"


async def test_rate_held_after_resume(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    """Right after a resume the agent has no rate yet; keep the last one."""
    await _setup(hass, entry)
    m = copy.deepcopy(METRICS)
    m["cpu"] = {}
    agent.metrics.side_effect = lambda window: copy.deepcopy(m)
    await _tick(hass, freezer)
    assert hass.states.get("sensor.norm_cpu_usage").state == "12.5"


async def test_auth_failure_starts_reauth(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    await _setup(hass, entry)
    agent.metrics.side_effect = HostvaneAuthError("401")
    await _tick(hass, freezer)
    flows = hass.config_entries.flow.async_progress_by_handler(DOMAIN)
    assert [f["context"]["source"] for f in flows] == ["reauth"]


async def test_setup_not_ready(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    agent.info.side_effect = HostvaneConnectionError("down")
    entry.add_to_hass(hass)
    await hass.config_entries.async_setup(entry.entry_id)
    assert entry.state is ConfigEntryState.SETUP_RETRY


async def test_new_mount_adds_entity(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    await _setup(hass, entry)
    m = copy.deepcopy(METRICS)
    m["filesystems"].append(
        {"id": "z", "mount": "/z", "used_percent": 93.1, "available": 1}
    )
    agent.metrics.side_effect = lambda window: copy.deepcopy(m)
    await _tick(hass, freezer)
    assert hass.states.get("sensor.norm_disk_z_usage").state == "93.1"


async def test_reboot_refreshes_info(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    await _setup(hass, entry)
    agent.info.side_effect = lambda: {**INFO, "boot_id": "boot-2", "kernel": "7.4.0"}
    agent.metrics.side_effect = lambda window: {
        **copy.deepcopy(METRICS),
        "boot_id": "boot-2",
    }
    await _tick(hass, freezer)
    device = _device(hass)
    assert device.sw_version == "7.4.0"
    assert hass.states.get("sensor.norm_kernel").state == "7.4.0"


async def test_wrong_host_is_failure(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    await _setup(hass, entry)
    agent.metrics.side_effect = lambda window: {
        **copy.deepcopy(METRICS),
        "host_id": "other",
    }
    await _tick(hass, freezer)
    assert hass.states.get("sensor.norm_status").state == "offline"


async def test_diagnostics_redacts_token(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    from custom_components.hostvane.diagnostics import (
        async_get_config_entry_diagnostics,
    )

    await _setup(hass, entry)
    diag = await async_get_config_entry_diagnostics(hass, entry)
    assert diag["entry"]["token"] == "**REDACTED**"
    assert diag["info"]["host_id"] == HOST_ID
